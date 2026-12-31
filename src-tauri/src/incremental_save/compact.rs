//! K5-B artımlı sıkıştırma motoru ("PDFium düzenlesin, lopdf yalnız değişen nesneleri artımlı
//! yazsın"; `docs/engineering/undo-redo-and-incremental-save-design.md` §9.1).
//!
//! `AGENTS.md` lopdf sınırlarına uyar:
//! - Yalnız job worker sınırında, session snapshot'ının geçici kopyası (`temp`) üzerinde,
//!   `atomic_write_pdf` içinde çağrılır.
//! - PDFium kanonik düzenleme, render ve doğrulama motorudur; lopdf yalnızca değişmemiş
//!   nesneleri elemek ve artımlı kuyruğu serileştirmek için kullanılır.
//! - Şifreli belgeler (kullanıcı parolalı ve yalnız sahip parolalı dahil) atlanır.
//! - Herhangi bir belirsizlik, sınır aşımı veya doğrulama uyuşmazlığında fail-closed olarak
//!   ham PDFium çıktısı (`temp`) dokunulmadan korunur (`WriteMode::AppendedUnminimized`).

use super::{
    find_xref_inconsistency, read_appended_section, validate_appended_section, InputFingerprint,
    RawDocument, RawPage, WriteMode,
};
use lopdf::xref::XrefEntry;
use lopdf::{Dictionary, Document, IncrementalDocument, LoadOptions, Object, ObjectId};
use parking_lot::{Mutex, MutexGuard, RwLock};
use pdfium_render::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::raw::c_int;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// §9.1 geçici eşiği: girdi boyutu üst sınırı (64 MiB).
pub(crate) const MAX_K5B_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Artımlı kuyruk üst sınırı (64 MiB).
pub(crate) const MAX_K5B_APPENDED_BYTES: usize = 64 * 1024 * 1024;
/// Tek bir ObjStm/XRef akışının açılabileceği üst sınır (64 MiB).
const MAX_DECOMPRESSED_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Özyinelemeli nesne karşılaştırma derinlik sınırı (aşım -> fail-safe `false`).
const MAX_COMPARE_DEPTH: usize = 64;
/// Render doğrulamasında kontrol edilecek en fazla sayfa sayısı.
const MAX_RENDER_VERIFY_PAGES: usize = 16;
/// Render doğrulama bitmap'inin uzun kenar piksel üst sınırı.
const MAX_VERIFY_RENDER_EDGE_PX: i32 = 400;
/// PDFium sayfa boyutu karşılaştırma toleransı (pt).
const PAGE_SIZE_EPSILON_PT: f32 = 0.01;
/// `FPDF_ANNOT`: açıklamalar ve form widget görünümleri render'a dahil.
const FPDF_ANNOT_RENDER_FLAG: c_int = 1;

/// K5-B sıkıştırma sonrası trailer'dan temizlenecek iç/stream anahtarları.
///
/// Kritik lopdf 0.46 düzeltmesi: `decode_xref_stream_with_limit` `/Length`, `/W`, `/Index`
/// anahtarlarını temizler ve `writer.rs` `/Filter` anahtarını siler; ancak önceki XRef
/// akışından kalan `/DecodeParms` (ör. PNG Predictor) silinmez. Burada açıkça temizlenir.
const INTERNAL_TRAILER_KEYS: &[&[u8]] = &[
    b"Size",
    b"Prev",
    b"XRefStm",
    b"Type",
    b"W",
    b"Index",
    b"Length",
    b"Filter",
    b"DecodeParms",
    b"DL",
    b"F",
    b"FFilter",
    b"FDecodeParms",
    b"Encrypt",
];

#[derive(Clone, Copy, Debug)]
pub(crate) struct CompactConfig {
    pub(crate) max_input_bytes: usize,
    pub(crate) max_appended_bytes: usize,
    #[cfg(test)]
    pub(crate) fault_injection: Option<CompactFault>,
}

impl Default for CompactConfig {
    fn default() -> Self {
        Self {
            max_input_bytes: MAX_K5B_INPUT_BYTES,
            max_appended_bytes: MAX_K5B_APPENDED_BYTES,
            #[cfg(test)]
            fault_injection: None,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum CompactFault {
    CorruptCompactedBeforeVerify,
    ForceRenderMismatch,
}

/// Rayon-güvenli hedefli yükleme filtresi.
///
/// `lopdf 0.46` varsayılan olarak `rayon` (`par_iter`) ile nesneleri iş parçacığı havuzunda
/// ayrıştırdığı için `thread_local!` filtre sessizce bozulur. Global `FILTER_LOCK` +
/// `ACTIVE_FILTER` ve RAII düşüş temizliğiyle tüm rayon iş parçacıkları aynı filtreyi görür.
struct WantedFilter {
    wanted_ids: HashSet<u32>,
    needed_containers: HashSet<u32>,
}

static FILTER_LOCK: Mutex<()> = Mutex::new(());
static ACTIVE_FILTER: RwLock<Option<Arc<WantedFilter>>> = RwLock::new(None);

struct ActiveFilterGuard<'a> {
    _lock: MutexGuard<'a, ()>,
}

impl<'a> ActiveFilterGuard<'a> {
    fn install(wanted_ids: HashSet<u32>, needed_containers: HashSet<u32>) -> Self {
        let lock = FILTER_LOCK.lock();
        *ACTIVE_FILTER.write() = Some(Arc::new(WantedFilter {
            wanted_ids,
            needed_containers,
        }));
        Self { _lock: lock }
    }
}

impl Drop for ActiveFilterGuard<'_> {
    fn drop(&mut self) {
        *ACTIVE_FILTER.write() = None;
    }
}

fn targeted_filter(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    let guard = ACTIVE_FILTER.read();
    let filter = guard.as_ref()?;
    match object {
        Object::Stream(stream) => {
            if stream.dict.has_type(b"ObjStm") {
                // Üst düzey nesnelerde lopdf yalnız `is_none()`'a bakar; `Object::Null` dönerek
                // stream klonundan kaçınır, ardından gereken ObjStm üyelerini aynı filtreyle süzer.
                (filter.needed_containers.contains(&id.0) || filter.wanted_ids.contains(&id.0))
                    .then_some((id, Object::Null))
            } else {
                // Stream'ler asla ObjStm içinde yer almaz; `Object::Null` sıfır klonla tutar.
                filter
                    .wanted_ids
                    .contains(&id.0)
                    .then_some((id, Object::Null))
            }
        }
        _ => filter
            .wanted_ids
            .contains(&id.0)
            .then(|| (id, object.clone())),
    }
}

/// Sayfa ağacı keşfi için akışsız (ObjStm hariç) hafif filtre.
fn non_stream_filter(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    match object {
        Object::Stream(stream) => stream
            .dict
            .has_type(b"ObjStm")
            .then_some((id, Object::Null)),
        _ => Some((id, object.clone())),
    }
}

/// Kardeş geçici dosya için RAII temizlik koruması.
struct SiblingTempGuard {
    path: PathBuf,
    armed: bool,
}

impl SiblingTempGuard {
    fn create_near(target: &Path) -> Result<(Self, File), String> {
        let parent = target
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let named = tempfile::Builder::new()
            .prefix(".k5b-compact-")
            .suffix(".pdf")
            .tempfile_in(parent)
            .map_err(|error| format!("K5-B geçici dosyası oluşturulamadı: {error}"))?;
        let (file, temp_path) = named.into_parts();
        let path = temp_path
            .keep()
            .map_err(|error| format!("K5-B geçici dosya yolu sabitlenemedi: {error}"))?;
        Ok((Self { path, armed: true }, file))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SiblingTempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// `FPDF_BITMAP` için RAII yok edici.
struct RawBitmap<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_BITMAP,
}

impl<'b> RawBitmap<'b> {
    fn create(bindings: &'b dyn PdfiumLibraryBindings, width: i32, height: i32) -> Option<Self> {
        let handle = bindings.FPDFBitmap_Create(width, height, 0);
        (!handle.is_null()).then_some(Self { bindings, handle })
    }
}

impl Drop for RawBitmap<'_> {
    fn drop(&mut self) {
        self.bindings.FPDFBitmap_Destroy(self.handle);
    }
}

/// Doğrulanmış, onarılmış ham PDFium artımlı çıktısı (`temp`) üzerinde K5-B sıkıştırmasını dener.
///
/// Başarılı olursa `temp` atomik olarak sıkıştırılmış dosya ile değiştirilir ve
/// `WriteMode::Appended` döner. Uygun değilse ya da herhangi bir adım/doğrulama başarısız
/// olursa `temp` dokunulmadan bırakılır, uyarı loglanır ve `WriteMode::AppendedUnminimized`
/// döner.
pub(crate) fn try_compact_appended_pdf_with_config(
    document: &RawDocument<'_>,
    temp: &Path,
    input: &InputFingerprint,
    appended_len: usize,
    affected_pages: &[u32],
    config: CompactConfig,
) -> WriteMode {
    match compact_inner(document, temp, input, appended_len, affected_pages, config) {
        Ok(mode) => mode,
        Err(reason) => {
            tracing::warn!(
                code = "K5B_COMPACT_FALLBACK",
                reason = %reason,
                "K5-B artımlı sıkıştırma uygulanamadı; ham PDFium artımlı çıktısı korunuyor"
            );
            WriteMode::AppendedUnminimized
        }
    }
}

enum DiffOutcome {
    AlreadyMinimal,
    Compacted {
        changed: Vec<(ObjectId, Object)>,
        changed_ids: HashSet<u32>,
    },
}

fn compact_inner(
    document: &RawDocument<'_>,
    temp: &Path,
    input: &InputFingerprint,
    appended_len: usize,
    affected_pages: &[u32],
    config: CompactConfig,
) -> Result<WriteMode, String> {
    // 1. Uygunluk kapıları (fail-closed -> AppendedUnminimized).
    if input.len > config.max_input_bytes {
        return Err(format!(
            "girdi boyutu ({}) K5-B sınırını ({}) aşıyor",
            input.len, config.max_input_bytes
        ));
    }
    if appended_len > config.max_appended_bytes {
        return Err(format!(
            "artımlı kuyruk ({appended_len}) K5-B sınırını ({}) aşıyor",
            config.max_appended_bytes
        ));
    }
    let security_revision = document
        .bindings
        .FPDF_GetSecurityHandlerRevision(document.handle);
    if security_revision != -1 {
        return Err(format!(
            "şifreli belge K5-B dışında (security handler revision: {security_revision})"
        ));
    }
    let Some(expected_input_startxref) = input.startxref.filter(|&offset| offset > 0) else {
        return Err("girdide geçerli startxref yok".to_string());
    };

    // 2. 1×-dosya-RAM okuma: `&buf[..input.len]` == kaynak, `&buf[..]` == PDFium çıktısı.
    let mut buf =
        std::fs::read(temp).map_err(|error| format!("ham artımlı çıktı okunamadı: {error}"))?;
    let raw_len = buf.len();
    if raw_len <= input.len {
        return Err("ham çıktı girdiden uzun değil".to_string());
    }
    if raw_len - input.len > config.max_appended_bytes {
        return Err(format!(
            "ham artımlı kuyruk ({}) K5-B sınırını ({}) aşıyor",
            raw_len - input.len,
            config.max_appended_bytes
        ));
    }

    // 3. İskelet geçişi (0 nesne RAM'de) + aday kümesi + hedefli yükleme + anlamsal fark.
    let (prev_meta, next_meta) = load_skeleton_pair(&buf, input.len, expected_input_startxref)?;
    let diff = compute_minimal_diff(&buf, input.len, &prev_meta, &next_meta)?;
    let (changed, changed_ids) = match diff {
        DiffOutcome::AlreadyMinimal => return Ok(WriteMode::Appended),
        DiffOutcome::Compacted {
            changed,
            changed_ids,
        } => (changed, changed_ids),
    };

    // 4. Kardeş geçici dosyaya akışlı artımlı yazım.
    let next_trailer = next_meta.trailer;
    let prev_xref_start = prev_meta.xref_start;
    let prev_max_id = prev_meta.max_id.max(prev_meta.reference_table.max_id());

    // Sıfır kopya: `buf` kaynak baytlarına kısaltılır ve IncrementalDocument'a taşınır.
    buf.truncate(input.len);
    let mut inc = IncrementalDocument::create_from(buf, prev_meta);
    sanitize_and_overlay_trailer(
        &mut inc.new_document.trailer,
        &next_trailer,
        prev_xref_start,
    )?;

    inc.new_document.max_id = inc.new_document.max_id.max(prev_max_id);
    for (id, obj) in changed {
        inc.new_document.max_id = inc.new_document.max_id.max(id.0);
        inc.new_document.objects.insert(id, obj);
    }

    let (mut temp_compacted, file) = SiblingTempGuard::create_near(temp)?;
    {
        let mut writer = BufWriter::new(file);
        inc.save_to(&mut writer)
            .map_err(|error| format!("lopdf artımlı sıkıştırma yazımı başarısız: {error}"))?;
        writer
            .flush()
            .map_err(|error| format!("sıkıştırılmış dosya flush edilemedi: {error}"))?;
        let file = writer
            .into_inner()
            .map_err(|error| format!("sıkıştırılmış dosya buffer'ı alınamadı: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("sıkıştırılmış dosya senkronize edilemedi: {error}"))?;
    }
    // Doğrulamadan önce tüm girdi tamponunu (`buf`) serbest bırak.
    drop(inc);

    #[cfg(test)]
    if matches!(
        config.fault_injection,
        Some(CompactFault::CorruptCompactedBeforeVerify)
    ) {
        let mut bytes = std::fs::read(temp_compacted.path())
            .map_err(|error| format!("test fault okuma hatası: {error}"))?;
        let last = bytes.len().saturating_sub(1);
        bytes[last] ^= 0xFF;
        std::fs::write(temp_compacted.path(), bytes)
            .map_err(|error| format!("test fault yazma hatası: {error}"))?;
    }

    // 5. Takas ÖNCESİ doğrulama (§9.1 koruma #2–#3).
    verify_compacted_output(
        document.bindings,
        temp,
        temp_compacted.path(),
        input,
        raw_len,
        affected_pages,
        &changed_ids,
        config,
    )?;

    // 6. Çapraz platform takas (`temp_compacted` -> `temp`).
    swap_compacted_into_temp(temp_compacted.path(), temp)?;
    temp_compacted.disarm();
    Ok(WriteMode::Appended)
}

fn load_skeleton(bytes: &[u8]) -> Result<Document, String> {
    let options = LoadOptions {
        filter: Some(|_, _| None),
        max_decompressed_size: Some(MAX_DECOMPRESSED_STREAM_BYTES),
        ..Default::default()
    };
    Document::load_mem_with_options(bytes, options)
        .map_err(|error| format!("lopdf iskelet yüklemesi başarısız: {error}"))
}

fn load_skeleton_pair(
    buf: &[u8],
    input_len: usize,
    expected_input_startxref: usize,
) -> Result<(Document, Document), String> {
    let prev_meta = load_skeleton(&buf[..input_len])?;
    let next_meta = load_skeleton(buf)?;
    if prev_meta.xref_recovery.is_some() || next_meta.xref_recovery.is_some() {
        return Err("lopdf xref onarımı bildirdi".to_string());
    }
    if crate::lopdf_compat::was_encrypted(&prev_meta)
        || crate::lopdf_compat::was_encrypted(&next_meta)
    {
        return Err("şifreli belge (lopdf defense-in-depth) K5-B dışında".to_string());
    }
    if prev_meta.xref_start == 0 || prev_meta.xref_start != expected_input_startxref {
        return Err(format!(
            "prev_meta.xref_start ({}) beklenen startxref ({expected_input_startxref}) ile uyuşmuyor",
            prev_meta.xref_start
        ));
    }
    Ok((prev_meta, next_meta))
}

fn compute_minimal_diff(
    buf: &[u8],
    input_len: usize,
    prev_meta: &Document,
    next_meta: &Document,
) -> Result<DiffOutcome, String> {
    let mut candidate_ids: BTreeMap<u32, u16> = BTreeMap::new();
    let mut next_containers: HashSet<u32> = HashSet::new();
    let mut prev_containers: HashSet<u32> = HashSet::new();
    let mut newly_freed_ids =
        find_newly_freed_in_tail_xref(buf, input_len, next_meta.xref_start, prev_meta)?;

    for (&obj_num, entry) in &next_meta.reference_table.entries {
        match *entry {
            XrefEntry::Normal { offset, generation } => {
                if (offset as usize) >= input_len {
                    candidate_ids.insert(obj_num, generation);
                }
            }
            XrefEntry::Compressed { container, .. } => {
                match next_meta.reference_table.get(container) {
                    Some(XrefEntry::Normal { offset, .. }) if (*offset as usize) >= input_len => {
                        candidate_ids.insert(obj_num, 0);
                        next_containers.insert(container);
                    }
                    Some(XrefEntry::Normal { .. }) => {
                        // Önceki revizyonda dokunulmamış ObjStm; açılmaz.
                    }
                    _ => {
                        return Err(format!(
                            "sıkıştırılmış nesne {obj_num} için geçersiz konteyner {container}"
                        ));
                    }
                }
            }
            XrefEntry::Free | XrefEntry::UnusableFree => {
                if obj_num > 0
                    && matches!(
                        prev_meta.reference_table.get(obj_num),
                        Some(XrefEntry::Normal { .. } | XrefEntry::Compressed { .. })
                    )
                {
                    newly_freed_ids.push(obj_num);
                }
            }
        }
    }

    if !newly_freed_ids.is_empty() {
        return Err(format!(
            "artımlı kuyruk {} adet yeni serbest (free) nesne içeriyor",
            newly_freed_ids.len()
        ));
    }
    if candidate_ids.is_empty() {
        return Err("artımlı kuyrukta aday nesne bulunamadı".to_string());
    }

    for &obj_num in candidate_ids.keys() {
        if let Some(XrefEntry::Compressed { container, .. }) =
            prev_meta.reference_table.get(obj_num)
        {
            prev_containers.insert(*container);
        }
    }

    let wanted_ids: HashSet<u32> = candidate_ids.keys().copied().collect();

    // Rayon-güvenli hedefli yükleme.
    let prev_objs = load_targeted(&buf[..input_len], wanted_ids.clone(), prev_containers)?;
    let mut next_objs = load_targeted(buf, wanted_ids.clone(), next_containers)?;

    if has_unresolved_stream(&prev_objs, &wanted_ids)
        || has_unresolved_stream(&next_objs, &wanted_ids)
    {
        return Err("dolaylı /Length çözülemeyen akış tespit edildi".to_string());
    }

    let outcome = diff_loaded_candidates(&candidate_ids, &prev_objs, &mut next_objs)?;
    drop(prev_objs);
    drop(next_objs);
    Ok(outcome)
}

fn diff_loaded_candidates(
    candidate_ids: &BTreeMap<u32, u16>,
    prev_objs: &Document,
    next_objs: &mut Document,
) -> Result<DiffOutcome, String> {
    let mut changed_object_ids: Vec<ObjectId> = Vec::new();
    let mut changed_ids: HashSet<u32> = HashSet::new();
    let mut omitted: usize = 0;

    // 1. geçiş: `next_objs.objects` değiştirilmeden ödünç alınır; böylece dolaylı `/Length`
    // nesnesinin numarası akış nesnesinden küçük olsa bile (`len_id.0 < stream_id.0`)
    // `same_stream_dict` her iki nesneyi de sıradan bağımsız görür.
    for (&obj_num, &next_gen) in candidate_ids {
        let next_id = (obj_num, next_gen);
        let Some(next_obj) = next_objs.objects.get(&next_id) else {
            return Err(format!(
                "aday nesne {obj_num} {next_gen} yeni revizyonda yüklenemedi"
            ));
        };
        if is_regenerated_structural(next_obj) {
            continue;
        }
        let unchanged = prev_objs.objects.get(&next_id).is_some_and(|prev_obj| {
            same_object(prev_obj, next_obj, candidate_ids, prev_objs, next_objs, 0)
        });
        if unchanged {
            omitted += 1;
        } else {
            changed_ids.insert(obj_num);
            changed_object_ids.push(next_id);
        }
    }

    if changed_object_ids.is_empty() {
        return Err("anlamsal fark 0 değişen nesne buldu (fail-closed geri dönüş)".to_string());
    }
    if omitted == 0 {
        return Ok(DiffOutcome::AlreadyMinimal);
    }

    // 2. geçiş: yalnız değişen nesneleri klonlamadan taşı.
    let mut changed = Vec::with_capacity(changed_object_ids.len());
    for id in changed_object_ids {
        let obj = next_objs
            .objects
            .remove(&id)
            .ok_or_else(|| format!("değişen nesne {} {} taşınamadı", id.0, id.1))?;
        changed.push((id, obj));
    }
    Ok(DiffOutcome::Compacted {
        changed,
        changed_ids,
    })
}

fn load_targeted(
    bytes: &[u8],
    wanted_ids: HashSet<u32>,
    needed_containers: HashSet<u32>,
) -> Result<Document, String> {
    let _guard = ActiveFilterGuard::install(wanted_ids, needed_containers);
    let options = LoadOptions {
        filter: Some(targeted_filter),
        max_decompressed_size: Some(MAX_DECOMPRESSED_STREAM_BYTES),
        ..Default::default()
    };
    Document::load_mem_with_options(bytes, options)
        .map_err(|error| format!("hedefli lopdf yüklemesi başarısız: {error}"))
}

/// `lopdf 0.46` xref ayrıştırıcısı serbest (`f` / tür 0) girdileri `reference_table.entries`
/// içine koymaz; önceki revizyondaki `Normal`/`Compressed` girdiler birleştirme sırasında
/// geri gelir. Bu yardımcı, artımlı kuyruktaki son xref bölümünü (klasik tablo veya XRef
/// akışı) doğrudan okuyarak önceden canlı olup şimdi serbest bırakılan nesne numaralarını
/// (`obj_num > 0`) tespit eder.
fn find_newly_freed_in_tail_xref(
    buf: &[u8],
    input_len: usize,
    xref_start: usize,
    prev_meta: &Document,
) -> Result<Vec<u32>, String> {
    if xref_start < input_len || xref_start >= buf.len() {
        return Err(format!(
            "son xref başlangıcı ({xref_start}) artımlı kuyruk dışında (input_len={input_len})"
        ));
    }
    let section = &buf[xref_start..];
    let trimmed = skip_pdf_ws(section);
    let was_live = |obj_num: u32| -> bool {
        obj_num > 0
            && matches!(
                prev_meta.reference_table.get(obj_num),
                Some(XrefEntry::Normal { .. } | XrefEntry::Compressed { .. })
            )
    };

    if let Some(after_xref) = trimmed.strip_prefix(b"xref") {
        let mut rest = skip_pdf_ws(after_xref);
        let mut freed = Vec::new();
        while !rest.is_empty() && !rest.starts_with(b"trailer") {
            let (start, next) = parse_ascii_u64(rest)
                .ok_or_else(|| "klasik xref alt bölüm başlangıcı okunamadı".to_string())?;
            let next = skip_pdf_ws(next);
            let (count, next) = parse_ascii_u64(next)
                .ok_or_else(|| "klasik xref alt bölüm sayısı okunamadı".to_string())?;
            rest = skip_pdf_ws(next);
            for i in 0..count {
                let (_, next) = parse_ascii_u64(rest)
                    .ok_or_else(|| "klasik xref girdi ofseti okunamadı".to_string())?;
                let next = skip_pdf_ws(next);
                let (_, next) = parse_ascii_u64(next)
                    .ok_or_else(|| "klasik xref girdi nesli okunamadı".to_string())?;
                let next = skip_pdf_ws(next);
                let flag = *next
                    .first()
                    .ok_or_else(|| "klasik xref girdi bayrağı eksik".to_string())?;
                if flag == b'f' {
                    if let Ok(obj_num) = u32::try_from(start.saturating_add(i)) {
                        if was_live(obj_num) {
                            freed.push(obj_num);
                        }
                    }
                } else if flag != b'n' {
                    return Err(format!("geçersiz xref bayrağı: {flag}"));
                }
                rest = skip_pdf_ws(&next[1..]);
            }
        }
        if !rest.starts_with(b"trailer") {
            return Err("klasik xref tablosu trailer ile sonlanmıyor".to_string());
        }
        let trailer_end = super::find_last(rest, b"startxref").unwrap_or(rest.len());
        let trailer_bytes = &rest[..trailer_end];
        if let Some(xref_stm) = parse_trailer_key_offset(trailer_bytes, b"/XRefStm") {
            match xref_stm {
                Some(offset) if offset >= input_len => {
                    return Err(format!(
                        "artımlı kuyruk hibrit /XRefStm ({offset}) içeriyor (fail-closed)"
                    ));
                }
                None => {
                    return Err(
                        "artımlı kuyrukta okunamayan /XRefStm var (fail-closed)".to_string()
                    );
                }
                Some(_) => {}
            }
        }
        return Ok(freed);
    }

    let (xref_obj_num, _) = parse_ascii_u64(trimmed)
        .ok_or_else(|| "artımlı kuyruk XRef akışı nesne numarası okunamadı".to_string())?;
    let xref_obj_num = u32::try_from(xref_obj_num)
        .ok()
        .filter(|&n| n > 0 && n < u32::MAX)
        .ok_or_else(|| {
            "artımlı kuyruk XRef akışı nesne numarası geçerli aralıkta değil".to_string()
        })?;
    let mut stream = load_single_xref_stream(buf, xref_start, xref_obj_num)?;
    if stream.is_compressed() {
        stream
            .decompress_with_limit(MAX_DECOMPRESSED_STREAM_BYTES)
            .map_err(|error| format!("XRef akışı açılamadı: {error}"))?;
    }
    let size = stream
        .dict
        .get(b"Size")
        .and_then(Object::as_i64)
        .map_err(|_| "XRef akışında /Size yok".to_string())?;
    let widths: Vec<usize> = stream
        .dict
        .get(b"W")
        .and_then(Object::as_array)
        .map_err(|_| "XRef akışında /W yok".to_string())?
        .iter()
        .map(|o| {
            o.as_i64()
                .ok()
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&w| w <= 8)
                .ok_or_else(|| "XRef akışı /W geçersiz".to_string())
        })
        .collect::<Result<_, _>>()?;
    if widths.len() != 3 {
        return Err(format!(
            "XRef akışı /W tam 3 elemanlı olmalı (bulunan: {})",
            widths.len()
        ));
    }
    let entry_width = widths[0] + widths[1] + widths[2];
    if entry_width == 0 {
        return Err("XRef akışı /W toplamı sıfır".to_string());
    }
    let index_pairs: Vec<i64> = match stream.dict.get(b"Index") {
        Ok(obj) => obj
            .as_array()
            .map_err(|_| "XRef akışı /Index dizi değil".to_string())?
            .iter()
            .map(|o| {
                o.as_i64()
                    .map_err(|_| "XRef akışı /Index tam sayı değil".to_string())
            })
            .collect::<Result<_, _>>()?,
        Err(_) => vec![0, size],
    };
    if !index_pairs.len().is_multiple_of(2) {
        return Err("XRef akışı /Index çift sayıda eleman içermeli".to_string());
    }
    let mut cursor = 0usize;
    let mut freed = Vec::new();
    for pair in index_pairs.as_chunks::<2>().0 {
        let start = u64::try_from(pair[0]).map_err(|_| "XRef /Index negatif".to_string())?;
        let count = u64::try_from(pair[1]).map_err(|_| "XRef /Index sayımı negatif".to_string())?;
        for i in 0..count {
            let end = cursor
                .checked_add(entry_width)
                .filter(|&e| e <= stream.content.len())
                .ok_or_else(|| "XRef akışı gövdesi kısa".to_string())?;
            let entry_type = if widths[0] == 0 {
                1u64
            } else {
                read_be_uint(&stream.content[cursor..cursor + widths[0]])
            };
            if entry_type == 0 {
                if let Ok(obj_num) = u32::try_from(start.saturating_add(i)) {
                    if was_live(obj_num) {
                        freed.push(obj_num);
                    }
                }
            }
            cursor = end;
        }
    }
    Ok(freed)
}

fn load_single_xref_stream(
    buf: &[u8],
    xref_start: usize,
    obj_num: u32,
) -> Result<lopdf::Stream, String> {
    let size = obj_num
        .checked_add(1)
        .filter(|_| obj_num > 0)
        .ok_or_else(|| "XRef akışı nesne numarası /Size için taşma üretiyor".to_string())?;
    let startxref_kw = super::find_last(buf, b"startxref")
        .filter(|&pos| pos > xref_start)
        .ok_or_else(|| "artımlı kuyrukta startxref bulunamadı".to_string())?;
    let obj_slice = &buf[xref_start..startxref_kw];
    let mut mini = Vec::with_capacity(obj_slice.len() + 128);
    mini.extend_from_slice(b"%PDF-1.7\n");
    let obj_offset = mini.len();
    mini.extend_from_slice(obj_slice);
    mini.push(b'\n');
    let mini_xref = mini.len();
    mini.extend_from_slice(
        format!(
            "xref\n0 1\n0000000000 65535 f \n{obj_num} 1\n{obj_offset:010} 00000 n \ntrailer\n<</Size {size}>>\nstartxref\n{mini_xref}\n%%EOF\n",
        )
        .as_bytes(),
    );
    let doc = Document::load_mem_with_options(
        &mini,
        LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED_STREAM_BYTES),
    )
    .map_err(|error| format!("artımlı kuyruk XRef akışı ayrıştırılamadı: {error}"))?;
    doc.objects
        .get(&(obj_num, 0))
        .and_then(|obj| obj.as_stream().ok())
        .cloned()
        .ok_or_else(|| "artımlı kuyruk XRef akışı bulunamadı".to_string())
}

/// Trailer sözlüğü baytları içinde tam `key` (ör. `b"/XRefStm"`) anahtarı varsa `Some(parsed_offset)`
/// döner (`None` -> anahtar yok; `Some(None)` -> anahtar var ama geçerli ofset okunamadı).
fn parse_trailer_key_offset(trailer: &[u8], key: &[u8]) -> Option<Option<usize>> {
    let mut from = 0;
    while let Some(at) = super::find_first(&trailer[from..], key) {
        let after = &trailer[from + at + key.len()..];
        if after.first().is_some_and(|b| {
            matches!(b, b'\0' | b'\t' | b'\n' | b'\x0C' | b'\r' | b' ') || b.is_ascii_digit()
        }) {
            let offset =
                parse_ascii_u64(skip_pdf_ws(after)).and_then(|(val, _)| usize::try_from(val).ok());
            return Some(offset);
        }
        from += at + 1;
    }
    None
}

fn skip_pdf_ws(bytes: &[u8]) -> &[u8] {
    let n = bytes
        .iter()
        .take_while(|b| matches!(b, b'\0' | b'\t' | b'\n' | b'\x0C' | b'\r' | b' '))
        .count();
    &bytes[n..]
}

fn parse_ascii_u64(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 19 {
        return None;
    }
    let val = std::str::from_utf8(&bytes[..digits]).ok()?.parse().ok()?;
    Some((val, &bytes[digits..]))
}

fn read_be_uint(bytes: &[u8]) -> u64 {
    let mut acc = 0u64;
    for &b in bytes {
        acc = (acc << 8) | u64::from(b);
    }
    acc
}

fn has_unresolved_stream(doc: &Document, ids: &HashSet<u32>) -> bool {
    for (&(obj_num, _), obj) in &doc.objects {
        if !ids.contains(&obj_num) {
            continue;
        }
        if let Object::Stream(stream) = obj {
            if stream.start_position.is_some() && stream.content.is_empty() {
                let is_explicit_zero = matches!(stream.dict.get(b"Length"), Ok(Object::Integer(0)));
                if !is_explicit_zero {
                    return true;
                }
            }
        }
    }
    false
}

fn is_regenerated_structural(object: &Object) -> bool {
    matches!(
        object.type_name().ok(),
        Some(b"XRef" | b"ObjStm" | b"Linearized")
    )
}

fn same_object(
    old: &Object,
    new: &Object,
    candidate_ids: &BTreeMap<u32, u16>,
    prev_objs: &Document,
    next_objs: &Document,
    depth: usize,
) -> bool {
    if depth > MAX_COMPARE_DEPTH {
        return false;
    }
    match (old, new) {
        (Object::Null, Object::Null) => true,
        (Object::Boolean(a), Object::Boolean(b)) => a == b,
        (Object::Integer(a), Object::Integer(b)) => a == b,
        (Object::Real(a), Object::Real(b)) => a.is_finite() && b.is_finite() && a == b,
        (Object::Name(a), Object::Name(b)) => a == b,
        (Object::Reference(a), Object::Reference(b)) => a == b,
        // ISO 32000-1 §7.3.4: Literal ve Hexadecimal dizgiler aynı bayt dizisidir.
        (Object::String(a, _), Object::String(b, _)) => a == b,
        (Object::Array(a), Object::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|(x, y)| same_object(x, y, candidate_ids, prev_objs, next_objs, depth + 1))
        }
        (Object::Dictionary(a), Object::Dictionary(b)) => {
            same_dictionary(a, b, candidate_ids, prev_objs, next_objs, depth + 1)
        }
        (Object::Stream(a), Object::Stream(b)) => {
            a.content == b.content
                && same_stream_dict(
                    &a.dict,
                    &b.dict,
                    a.content.len(),
                    candidate_ids,
                    prev_objs,
                    next_objs,
                    depth + 1,
                )
        }
        _ => false,
    }
}

fn same_dictionary(
    old: &Dictionary,
    new: &Dictionary,
    candidate_ids: &BTreeMap<u32, u16>,
    prev_objs: &Document,
    next_objs: &Document,
    depth: usize,
) -> bool {
    if old.len() != new.len() {
        return false;
    }
    for (key, val_old) in old.iter() {
        let Ok(val_new) = new.get(key) else {
            return false;
        };
        if !same_object(val_old, val_new, candidate_ids, prev_objs, next_objs, depth) {
            return false;
        }
    }
    true
}

fn same_stream_dict(
    old: &Dictionary,
    new: &Dictionary,
    stream_len: usize,
    candidate_ids: &BTreeMap<u32, u16>,
    prev_objs: &Document,
    next_objs: &Document,
    depth: usize,
) -> bool {
    if old.len() != new.len() {
        return false;
    }
    for (key, val_old) in old.iter() {
        let Ok(val_new) = new.get(key) else {
            return false;
        };
        if key == b"Length" {
            if same_object(val_old, val_new, candidate_ids, prev_objs, next_objs, depth) {
                continue;
            }
            if let (Object::Reference(len_id), Object::Integer(new_len)) = (val_old, val_new) {
                let matches_content_len = i64::try_from(stream_len).ok() == Some(*new_len);
                let length_obj_untouched = match candidate_ids.get(&len_id.0) {
                    None => true,
                    Some(&cand_gen) if cand_gen == len_id.1 => {
                        // PDFium dolaylı `/Length` nesnesini değiştirmeden kuyruğa yeniden yazdıysa
                        // o nesne de atlanır ve önceki revizyondaki değeri `new_len` olarak kalır.
                        prev_objs.objects.get(len_id) == Some(&Object::Integer(*new_len))
                            && next_objs.objects.get(len_id) == Some(&Object::Integer(*new_len))
                    }
                    Some(_) => false,
                };
                if matches_content_len && length_obj_untouched {
                    continue;
                }
            }
            return false;
        }
        if !same_object(val_old, val_new, candidate_ids, prev_objs, next_objs, depth) {
            return false;
        }
    }
    true
}

pub(super) fn sanitize_and_overlay_trailer(
    trailer: &mut Dictionary,
    next_trailer: &Dictionary,
    prev_xref_start: usize,
) -> Result<(), String> {
    if prev_xref_start == 0 {
        return Err("prev_xref_start sıfır olamaz".to_string());
    }
    for key in INTERNAL_TRAILER_KEYS {
        trailer.remove(key);
    }
    for (key, value) in next_trailer.iter() {
        if !INTERNAL_TRAILER_KEYS
            .iter()
            .any(|internal| internal == &key.as_slice())
        {
            trailer.set(key.clone(), value.clone());
        }
    }
    trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| "sıkıştırılmış trailer geçerli /Root referansı içermiyor".to_string())?;
    trailer.set(
        "Prev",
        Object::Integer(
            i64::try_from(prev_xref_start)
                .map_err(|_| "prev_xref_start i64 aralığını aşıyor".to_string())?,
        ),
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_compacted_output(
    bindings: &dyn PdfiumLibraryBindings,
    raw_temp: &Path,
    compacted_path: &Path,
    input: &InputFingerprint,
    raw_len: usize,
    affected_pages: &[u32],
    changed_ids: &HashSet<u32>,
    config: CompactConfig,
) -> Result<(), String> {
    let compacted_len = usize::try_from(
        std::fs::metadata(compacted_path)
            .map_err(|error| format!("sıkıştırılmış dosya metadata'sı okunamadı: {error}"))?
            .len(),
    )
    .map_err(|_| "sıkıştırılmış dosya boyutu usize sınırını aşıyor".to_string())?;

    if compacted_len >= raw_len {
        return Err(format!(
            "sıkıştırılmış çıktı ({compacted_len}) ham çıktıdan ({raw_len}) küçük değil"
        ));
    }

    // §4.3: önek SHA-256 + startxref > input.len + /Prev == input.startxref.
    let compacted_appended = read_appended_section(compacted_path, input)
        .map_err(|error| format!("sıkıştırılmış çıktı okunamadı: {error}"))?
        .map_err(|failure| {
            format!(
                "sıkıştırılmış önek doğrulaması başarısız: {}",
                failure.detail
            )
        })?;
    validate_appended_section(input, &compacted_appended).map_err(|failure| {
        format!(
            "sıkıştırılmış kuyruk doğrulaması başarısız: {}",
            failure.detail
        )
    })?;
    drop(compacted_appended);

    // S4: tam xref zinciri tutarlılığı.
    let compacted_bytes = std::fs::read(compacted_path)
        .map_err(|error| format!("sıkıştırılmış çıktı S4 için okunamadı: {error}"))?;
    if let Some(inconsistency) = find_xref_inconsistency(&compacted_bytes) {
        return Err(format!(
            "sıkıştırılmış çıktıda xref tutarsızlığı: {inconsistency}"
        ));
    }

    // PDFium yeniden açma ve eşdeğerlik doğrulaması.
    // Tüm handle'lar kapsam sonunda (takastan önce) kapatılır (Windows için zorunlu).
    let raw_str = raw_temp
        .to_str()
        .ok_or_else(|| "ham temp yolu UTF-8 değil".to_string())?;
    let compacted_str = compacted_path
        .to_str()
        .ok_or_else(|| "sıkıştırılmış temp yolu UTF-8 değil".to_string())?;

    let raw_doc = RawDocument::open(bindings, raw_str, None)
        .ok_or_else(|| "ham temp PDFium tarafından açılamadı".to_string())?;
    let compacted_doc = RawDocument::open(bindings, compacted_str, None)
        .ok_or_else(|| "sıkıştırılmış çıktı PDFium tarafından açılamadı".to_string())?;

    let raw_pages = raw_doc.page_count().map_err(|failure| failure.detail)?;
    let compacted_pages = compacted_doc
        .page_count()
        .map_err(|failure| failure.detail)?;
    if raw_pages != compacted_pages {
        return Err(format!(
            "sayfa sayısı uyuşmuyor: ham={raw_pages}, sıkıştırılmış={compacted_pages}"
        ));
    }

    let raw_sigs = bindings.FPDF_GetSignatureCount(raw_doc.handle);
    let compacted_sigs = bindings.FPDF_GetSignatureCount(compacted_doc.handle);
    if raw_sigs != compacted_sigs {
        return Err(format!(
            "imza sayısı uyuşmuyor: ham={raw_sigs}, sıkıştırılmış={compacted_sigs}"
        ));
    }

    let page_count = u32::from(raw_pages);
    for page_index in 0..page_count {
        let mut raw_size = FS_SIZEF {
            width: 0.0,
            height: 0.0,
        };
        let mut comp_size = FS_SIZEF {
            width: 0.0,
            height: 0.0,
        };
        let raw_ok = bindings.is_true(bindings.FPDF_GetPageSizeByIndexF(
            raw_doc.handle,
            page_index as c_int,
            &mut raw_size,
        ));
        let comp_ok = bindings.is_true(bindings.FPDF_GetPageSizeByIndexF(
            compacted_doc.handle,
            page_index as c_int,
            &mut comp_size,
        ));
        if !raw_ok || !comp_ok {
            return Err(format!("sayfa {page_index} boyutu PDFium'dan okunamadı"));
        }
        if (raw_size.width - comp_size.width).abs() > PAGE_SIZE_EPSILON_PT
            || (raw_size.height - comp_size.height).abs() > PAGE_SIZE_EPSILON_PT
        {
            return Err(format!(
                "sayfa {page_index} boyutu uyuşmuyor: ham={}x{}, sıkıştırılmış={}x{}",
                raw_size.width, raw_size.height, comp_size.width, comp_size.height
            ));
        }
    }

    let verify_pages =
        select_verify_pages(affected_pages, changed_ids, &compacted_bytes, page_count);
    drop(compacted_bytes);

    for page_index in verify_pages {
        let raw_page = RawPage::load(&raw_doc, page_index).map_err(|failure| failure.detail)?;
        let comp_page =
            RawPage::load(&compacted_doc, page_index).map_err(|failure| failure.detail)?;

        let raw_annots = bindings.FPDFPage_GetAnnotCount(raw_page.handle);
        let comp_annots = bindings.FPDFPage_GetAnnotCount(comp_page.handle);
        if raw_annots != comp_annots {
            return Err(format!(
                "sayfa {page_index} açıklama sayısı uyuşmuyor: ham={raw_annots}, sıkıştırılmış={comp_annots}"
            ));
        }
        let raw_rot = bindings.FPDFPage_GetRotation(raw_page.handle);
        let comp_rot = bindings.FPDFPage_GetRotation(comp_page.handle);
        if raw_rot != comp_rot {
            return Err(format!(
                "sayfa {page_index} rotasyonu uyuşmuyor: ham={raw_rot}, sıkıştırılmış={comp_rot}"
            ));
        }

        let raw_hash = render_page_sha256(bindings, raw_page.handle)?;
        let comp_hash = render_page_sha256(bindings, comp_page.handle)?;

        #[cfg(test)]
        if matches!(
            config.fault_injection,
            Some(CompactFault::ForceRenderMismatch)
        ) {
            return Err(format!(
                "test fault: sayfa {page_index} render özeti uyuşmazlığı simüle edildi"
            ));
        }
        let _ = config;

        if raw_hash != comp_hash {
            return Err(format!("sayfa {page_index} piksel render özeti uyuşmuyor"));
        }
    }

    drop(compacted_doc);
    drop(raw_doc);
    Ok(())
}

fn select_verify_pages(
    affected_pages: &[u32],
    changed_ids: &HashSet<u32>,
    compacted_bytes: &[u8],
    page_count: u32,
) -> Vec<u32> {
    if page_count == 0 {
        return Vec::new();
    }
    let mut pages: Vec<u32> = affected_pages
        .iter()
        .copied()
        .filter(|&page| page < page_count)
        .collect();

    if pages.is_empty() && !changed_ids.is_empty() {
        let options = LoadOptions {
            filter: Some(non_stream_filter),
            max_decompressed_size: Some(MAX_DECOMPRESSED_STREAM_BYTES),
            ..Default::default()
        };
        if let Ok(doc) = Document::load_mem_with_options(compacted_bytes, options) {
            for (page_num, page_id) in doc.get_pages() {
                if let Some(zero_based) = page_num.checked_sub(1) {
                    if zero_based < page_count && changed_ids.contains(&page_id.0) {
                        pages.push(zero_based);
                    }
                }
            }
        }
    }

    if pages.is_empty() {
        pages.push(0);
        if page_count > 1 {
            pages.push(page_count - 1);
        }
    }

    pages.sort_unstable();
    pages.dedup();
    cap_verify_pages(pages)
}

fn cap_verify_pages(pages: Vec<u32>) -> Vec<u32> {
    let n = pages.len();
    if n <= MAX_RENDER_VERIFY_PAGES {
        return pages;
    }
    // İlk 8 + orta 4 + son 4 (tekrarsız, sıralı, <= 16).
    let mut sampled = Vec::with_capacity(MAX_RENDER_VERIFY_PAGES);
    sampled.extend_from_slice(&pages[..8]);
    let mid_region_len = n - 12;
    let mid_start = 8 + mid_region_len.saturating_sub(4) / 2;
    let mid_end = (mid_start + 4).min(n - 4);
    sampled.extend_from_slice(&pages[mid_start..mid_end]);
    sampled.extend_from_slice(&pages[n - 4..]);
    sampled.sort_unstable();
    sampled.dedup();
    sampled
}

fn render_dimensions(width_pt: f32, height_pt: f32, max_edge: i32) -> (i32, i32) {
    let w = if width_pt.is_finite() && width_pt > 0.0 {
        f64::from(width_pt)
    } else {
        1.0
    };
    let h = if height_pt.is_finite() && height_pt > 0.0 {
        f64::from(height_pt)
    } else {
        1.0
    };
    let max_dim = w.max(h);
    let scale = f64::from(max_edge) / max_dim;
    let pw = (w * scale).round().clamp(1.0, f64::from(max_edge)) as i32;
    let ph = (h * scale).round().clamp(1.0, f64::from(max_edge)) as i32;
    (pw, ph)
}

fn render_page_sha256(
    bindings: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
) -> Result<[u8; 32], String> {
    let width_pt = bindings.FPDF_GetPageWidthF(page);
    let height_pt = bindings.FPDF_GetPageHeightF(page);
    let (bw, bh) = render_dimensions(width_pt, height_pt, MAX_VERIFY_RENDER_EDGE_PX);
    let bitmap = RawBitmap::create(bindings, bw, bh)
        .ok_or_else(|| "PDFium doğrulama bitmap'i oluşturulamadı".to_string())?;
    bindings.FPDFBitmap_FillRect(bitmap.handle, 0, 0, bw, bh, 0xFFFF_FFFF);
    bindings.FPDF_RenderPageBitmap(bitmap.handle, page, 0, 0, bw, bh, 0, FPDF_ANNOT_RENDER_FLAG);
    let stride = usize::try_from(bindings.FPDFBitmap_GetStride(bitmap.handle))
        .map_err(|_| "geçersiz bitmap stride".to_string())?;
    let row_bytes = (bw as usize) * 4;
    if stride < row_bytes {
        return Err("bitmap stride satır genişliğinden küçük".to_string());
    }
    let buffer_ptr = bindings.FPDFBitmap_GetBuffer(bitmap.handle) as *const u8;
    if buffer_ptr.is_null() {
        return Err("PDFium bitmap tamponu boş".to_string());
    }
    let total_bytes = stride
        .checked_mul(bh as usize)
        .ok_or_else(|| "bitmap boyutu taştı".to_string())?;
    // SAFETY: `bitmap` canlı ve geçerli bir `FPDF_BITMAP`; PDFium en az `stride * bh` bayt
    // ayırmıştır ve `bitmap` bu kapsam sonuna kadar yok edilmez.
    let pixels = unsafe { std::slice::from_raw_parts(buffer_ptr, total_bytes) };
    let mut hasher = Sha256::new();
    for row in 0..(bh as usize) {
        let start = row * stride;
        hasher.update(&pixels[start..start + row_bytes]);
    }
    Ok(hasher.finalize().into())
}

#[cfg(unix)]
fn swap_compacted_into_temp(compacted: &Path, temp: &Path) -> Result<(), String> {
    std::fs::rename(compacted, temp)
        .map_err(|error| format!("sıkıştırılmış dosya temp üzerine taşınamadı: {error}"))
}

#[cfg(windows)]
fn swap_compacted_into_temp(compacted: &Path, temp: &Path) -> Result<(), String> {
    let backup = temp.with_extension("k5b-backup.pdf");
    let _ = std::fs::remove_file(&backup);
    std::fs::rename(temp, &backup)
        .map_err(|error| format!("ham temp yedeğe alınamadı: {error}"))?;
    if let Err(error) = std::fs::rename(compacted, temp) {
        let _ = std::fs::rename(&backup, temp);
        return Err(format!(
            "sıkıştırılmış dosya temp üzerine taşınamadı: {error}"
        ));
    }
    let _ = std::fs::remove_file(&backup);
    Ok(())
}

#[cfg(test)]
pub(super) fn verify_compacted_output_for_test(
    bindings: &dyn PdfiumLibraryBindings,
    raw_temp: &Path,
    compacted_path: &Path,
    input: &InputFingerprint,
    raw_len: usize,
) -> Result<(), String> {
    verify_compacted_output(
        bindings,
        raw_temp,
        compacted_path,
        input,
        raw_len,
        &[],
        &HashSet::new(),
        CompactConfig::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Stream};

    #[test]
    fn same_object_handles_floats_strings_dicts_streams_and_depth_cap() {
        let empty_candidates = BTreeMap::new();
        let empty_doc = Document::new();

        // Integer vs Real never coerced.
        assert!(!same_object(
            &Object::Integer(1),
            &Object::Real(1.0),
            &empty_candidates,
            &empty_doc,
            &empty_doc,
            0
        ));
        // NaN fails safe.
        assert!(!same_object(
            &Object::Real(f32::NAN),
            &Object::Real(f32::NAN),
            &empty_candidates,
            &empty_doc,
            &empty_doc,
            0
        ));
        // Literal vs Hexadecimal string with same bytes are equal.
        assert!(same_object(
            &Object::String(b"hello".to_vec(), lopdf::StringFormat::Literal),
            &Object::String(b"hello".to_vec(), lopdf::StringFormat::Hexadecimal),
            &empty_candidates,
            &empty_doc,
            &empty_doc,
            0
        ));
        // Dictionary equality is key-order independent.
        let mut d1 = Dictionary::new();
        d1.set("A", 1);
        d1.set("B", 2);
        let mut d2 = Dictionary::new();
        d2.set("B", 2);
        d2.set("A", 1);
        assert!(same_object(
            &Object::Dictionary(d1),
            &Object::Dictionary(d2),
            &empty_candidates,
            &empty_doc,
            &empty_doc,
            0
        ));

        // Stream ignores start_position and accepts untouched indirect /Length -> direct Integer.
        let mut s_old = Stream::new(dictionary! {}, b"ABCD".to_vec());
        // `Stream::new` overwrites `/Length` with `content.len()`; restore indirect reference.
        s_old.dict.set("Length", Object::Reference((99, 0)));
        s_old.start_position = Some(123);
        let s_new = Stream::new(dictionary! {}, b"ABCD".to_vec());
        assert!(same_object(
            &Object::Stream(s_old.clone()),
            &Object::Stream(s_new.clone()),
            &empty_candidates,
            &empty_doc,
            &empty_doc,
            0
        ));
        // If indirect /Length object WAS modified in tail, stream is NOT considered equal.
        let mut modified_candidates = BTreeMap::new();
        modified_candidates.insert(99, 0);
        let mut prev_len_doc = Document::new();
        prev_len_doc.objects.insert((99, 0), Object::Integer(4));
        let mut next_len_doc = Document::new();
        next_len_doc.objects.insert((99, 0), Object::Integer(5));
        assert!(!same_object(
            &Object::Stream(s_old.clone()),
            &Object::Stream(s_new.clone()),
            &modified_candidates,
            &prev_len_doc,
            &next_len_doc,
            0
        ));
        // If indirect /Length object was re-emitted UNCHANGED in tail, stream IS equal.
        next_len_doc.objects.insert((99, 0), Object::Integer(4));
        assert!(same_object(
            &Object::Stream(s_old),
            &Object::Stream(s_new),
            &modified_candidates,
            &prev_len_doc,
            &next_len_doc,
            0
        ));

        // Depth cap > 64 fails safe (`false`).
        let mut deep = Object::Integer(7);
        for _ in 0..=MAX_COMPARE_DEPTH {
            deep = Object::Array(vec![deep]);
        }
        assert!(!same_object(
            &deep,
            &deep,
            &empty_candidates,
            &empty_doc,
            &empty_doc,
            0
        ));
    }

    #[test]
    fn cap_verify_pages_samples_first_middle_last_within_sixteen() {
        let small: Vec<u32> = (0..10).collect();
        assert_eq!(cap_verify_pages(small.clone()), small);

        let seventeen: Vec<u32> = (0..17).collect();
        let sampled17 = cap_verify_pages(seventeen);
        assert_eq!(sampled17.len(), 16);
        assert_eq!(&sampled17[..8], &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(&sampled17[12..], &[13, 14, 15, 16]);

        let hundred: Vec<u32> = (0..100).collect();
        let sampled100 = cap_verify_pages(hundred);
        assert_eq!(sampled100.len(), 16);
        assert_eq!(&sampled100[..8], &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(&sampled100[12..], &[96, 97, 98, 99]);
    }

    #[test]
    fn sanitize_trailer_strips_decode_parms_and_internal_keys_and_sets_prev() {
        let mut trailer = dictionary! {
            "Root" => Object::Reference((1, 0)),
            "Filter" => "FlateDecode",
            "DecodeParms" => dictionary! { "Predictor" => 12, "Columns" => 5 },
            "W" => vec![1.into(), 2.into(), 1.into()],
            "Index" => vec![0.into(), 5.into()],
            "Length" => 42,
            "XRefStm" => 100,
            "Encrypt" => Object::Reference((9, 0)),
            "Size" => 10,
            "Prev" => 50,
            "Info" => Object::Reference((2, 0)),
        };
        let next_trailer = dictionary! {
            "Root" => Object::Reference((1, 0)),
            "Info" => Object::Reference((3, 0)),
            "ID" => vec![Object::string_literal("a"), Object::string_literal("b")],
            "DecodeParms" => dictionary! { "Predictor" => 12, "Columns" => 5 },
        };
        sanitize_and_overlay_trailer(&mut trailer, &next_trailer, 999).unwrap();

        for forbidden in [
            b"Filter".as_slice(),
            b"DecodeParms",
            b"W",
            b"Index",
            b"Length",
            b"XRefStm",
            b"Encrypt",
            b"Size",
        ] {
            assert!(
                !trailer.has(forbidden),
                "stale key {:?} must be stripped",
                String::from_utf8_lossy(forbidden)
            );
        }
        assert_eq!(trailer.get(b"Root").unwrap(), &Object::Reference((1, 0)));
        assert_eq!(trailer.get(b"Info").unwrap(), &Object::Reference((3, 0)));
        assert!(trailer.has(b"ID"));
        assert_eq!(trailer.get(b"Prev").unwrap(), &Object::Integer(999));
    }

    #[test]
    fn newly_freed_objects_in_tail_trigger_fail_closed_bailout() {
        let mut base = Document::with_version("1.7");
        let pages_id = base.new_object_id();
        let extra_id = base.add_object(Object::Integer(42));
        let page_id = base.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        });
        base.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = base.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        base.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        base.save_to(&mut bytes).unwrap();
        let input_len = bytes.len();
        let prev_xref = super::super::last_startxref(&bytes).unwrap().1;

        // Append a valid incremental revision that frees `extra_id`.
        let xref_offset = bytes.len();
        bytes.extend_from_slice(
            format!(
                "xref\n{} 1\n0000000000 00001 f \ntrailer\n<</Size {}/Root {} 0 R/Prev {}>>\nstartxref\n{}\n%%EOF\n",
                extra_id.0,
                base.max_id + 1,
                catalog_id.0,
                prev_xref,
                xref_offset
            )
            .as_bytes(),
        );
        let (prev_meta, next_meta) = load_skeleton_pair(&bytes, input_len, prev_xref).unwrap();
        let err = compute_minimal_diff(&bytes, input_len, &prev_meta, &next_meta)
            .err()
            .expect("newly_freed_ids must bail out");
        assert!(err.contains("serbest"), "{err}");
    }

    #[test]
    fn zero_changed_objects_in_tail_trigger_fail_closed_bailout() {
        let mut base = Document::with_version("1.7");
        let pages_id = base.new_object_id();
        let page_id = base.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        });
        base.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = base.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        base.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        base.save_to(&mut bytes).unwrap();
        let input_len = bytes.len();
        let prev_xref = super::super::last_startxref(&bytes).unwrap().1;

        // Re-emit identical `page_id` unchanged in incremental tail.
        let prev_doc = Document::load_mem(&bytes).unwrap();
        let mut inc = IncrementalDocument::create_from(bytes.clone(), prev_doc);
        inc.opt_clone_object_to_new_document(page_id).unwrap();
        let mut appended = Vec::new();
        inc.save_to(&mut appended).unwrap();

        let (prev_meta, next_meta) = load_skeleton_pair(&appended, input_len, prev_xref).unwrap();
        let err = compute_minimal_diff(&appended, input_len, &prev_meta, &next_meta)
            .err()
            .expect("changed.is_empty() must bail out");
        assert!(err.contains("0 değişen nesne"), "{err}");
    }

    #[test]
    fn newly_freed_objects_in_xref_stream_tail_trigger_fail_closed_bailout() {
        let mut base = Document::with_version("1.5");
        let pages_id = base.new_object_id();
        let extra_id = base.add_object(Object::Integer(99));
        let page_id = base.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        });
        base.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = base.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        base.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        base.save_to(&mut bytes).unwrap();
        let input_len = bytes.len();
        let prev_xref = super::super::last_startxref(&bytes).unwrap().1;

        // Append a PDF 1.5 XRef stream with a type-0 entry freeing live `extra_id`.
        let xref_obj_num = base.max_id + 1;
        let xref_offset = bytes.len();
        let size = xref_obj_num + 1;
        // W = [1 4 1] (6 bytes/entry): type=0 (free), next_free=0, gen=1.
        let entry: [u8; 6] = [0, 0, 0, 0, 0, 1];
        bytes.extend_from_slice(
            format!(
                "{xref_obj_num} 0 obj\n<</Type /XRef /Size {size} /Root {} 0 R /Prev {prev_xref} /W [1 4 1] /Index [{} 1] /Length {}>>\nstream\n",
                catalog_id.0,
                extra_id.0,
                entry.len()
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(&entry);
        bytes.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
        );

        let (prev_meta, next_meta) = load_skeleton_pair(&bytes, input_len, prev_xref).unwrap();
        let err = compute_minimal_diff(&bytes, input_len, &prev_meta, &next_meta)
            .err()
            .expect("XRef stream type-0 free entry must bail out");
        assert!(err.contains("serbest"), "{err}");
    }

    #[test]
    fn diff_loaded_candidates_is_order_independent_when_indirect_length_precedes_stream() {
        // len_id (2, 0) has a LOWER object number than stream_id (5, 0) in BTreeMap order.
        let len_id: ObjectId = (2, 0);
        let stream_id: ObjectId = (5, 0);
        let page_id: ObjectId = (7, 0);

        let mut prev_objs = Document::new();
        prev_objs.objects.insert(len_id, Object::Integer(4));
        let mut s_old = Stream::new(dictionary! {}, b"WXYZ".to_vec());
        s_old.dict.set("Length", Object::Reference(len_id));
        prev_objs.objects.insert(stream_id, Object::Stream(s_old));
        prev_objs.objects.insert(
            page_id,
            Object::Dictionary(dictionary! { "Type" => "Page", "Rotate" => 0 }),
        );

        let mut next_objs = Document::new();
        next_objs.objects.insert(len_id, Object::Integer(4));
        let s_new = Stream::new(dictionary! {}, b"WXYZ".to_vec());
        next_objs.objects.insert(stream_id, Object::Stream(s_new));
        next_objs.objects.insert(
            page_id,
            Object::Dictionary(dictionary! { "Type" => "Page", "Rotate" => 90 }),
        );

        let mut candidate_ids = BTreeMap::new();
        candidate_ids.insert(len_id.0, 0);
        candidate_ids.insert(stream_id.0, 0);
        candidate_ids.insert(page_id.0, 0);

        let DiffOutcome::Compacted {
            changed,
            changed_ids,
        } = diff_loaded_candidates(&candidate_ids, &prev_objs, &mut next_objs).unwrap()
        else {
            panic!("expected Compacted outcome omitting both len_id and stream_id");
        };
        assert_eq!(changed.len(), 1, "only page_id should remain changed");
        assert_eq!(changed[0].0, page_id);
        assert!(changed_ids.contains(&page_id.0));
        assert!(!changed_ids.contains(&stream_id.0));
        assert!(!changed_ids.contains(&len_id.0));
    }

    #[test]
    fn tail_xref_fails_closed_on_missing_trailer_hybrid_xrefstm_and_malformed_w_or_index() {
        let prev_meta = Document::new();

        // 1. Classic xref truncated before `trailer`.
        let truncated = b"%PDF-1.7\nxref\n0 1\n0000000000 65535 f \n";
        let err = find_newly_freed_in_tail_xref(truncated, 9, 9, &prev_meta).unwrap_err();
        assert!(err.contains("trailer"), "{err}");

        // 2. Classic tail trailer carrying hybrid `/XRefStm >= input_len`.
        let hybrid_tail =
            b"%PDF-1.7\nxref\n0 1\n0000000000 65535 f \ntrailer\n<</Size 2/XRefStm 200>>\nstartxref\n9\n%%EOF\n";
        let err = find_newly_freed_in_tail_xref(hybrid_tail, 9, 9, &prev_meta).unwrap_err();
        assert!(err.contains("/XRefStm"), "{err}");

        // 3. XRef stream with 4-element `/W`.
        let bad_w = b"%PDF-1.5\n5 0 obj\n<</Type /XRef /Size 6 /W [1 2 1 1] /Length 5>>\nstream\n\x00\x00\x00\x00\x00\nendstream\nendobj\nstartxref\n9\n%%EOF\n";
        let err = find_newly_freed_in_tail_xref(bad_w, 9, 9, &prev_meta).unwrap_err();
        assert!(err.contains("tam 3 elemanlı"), "{err}");

        // 4. XRef stream with odd-length `/Index`.
        let bad_index = b"%PDF-1.5\n5 0 obj\n<</Type /XRef /Size 6 /W [1 2 1] /Index [0 1 2] /Length 4>>\nstream\n\x00\x00\x00\x00\nendstream\nendobj\nstartxref\n9\n%%EOF\n";
        let err = find_newly_freed_in_tail_xref(bad_index, 9, 9, &prev_meta).unwrap_err();
        assert!(err.contains("çift sayıda"), "{err}");

        // 5. XRef stream with `obj_num == 0` or `u32::MAX`.
        let bad_num = b"%PDF-1.5\n0 0 obj\n<</Type /XRef /Size 1 /W [1 2 1] /Length 0>>\nstream\n\nendstream\nendobj\nstartxref\n9\n%%EOF\n";
        let err = find_newly_freed_in_tail_xref(bad_num, 9, 9, &prev_meta).unwrap_err();
        assert!(err.contains("geçerli aralıkta değil"), "{err}");
    }
}
