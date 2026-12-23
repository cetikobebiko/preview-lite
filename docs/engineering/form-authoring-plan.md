# Form Alanı Oluşturma (Form Tasarlama) — Uygulama Planı

Önkoşul: `form-filling-plan.md` (Faz 0–3 ve incremental save) tamamlandı. Referans: PdfCraft
0.8.0 `crates/forms/src/author.rs` (MIT OR Apache-2.0); davranış ve kenar durumları referans
alınır, kod taşınmaz.

Hedef: kullanıcı sayfaya yeni alan (metin, çok satırlı metin, checkbox, radio, açılır liste,
liste kutusu) çizebilsin; mevcut alanı taşıyıp boyutlandırabilsin, silebilsin ve
özelliklerini (ad, zorunlu, salt okunur, en fazla karakter, seçenekler, ipucu) değiştirebilsin.
Oluşturulan alanlar mevcut doldurma yoluyla (Faz 1–3) okunur ve doldurulur.

---

## 1. Mevcut durum

| Katman | Durum |
|---|---|
| Okuma/doldurma | Var: `forms.rs` (okuma), `forms/fill.rs` (ham PDFium FORM API, artımlı kayıt), `FormLayer` + taslak/commit denetleyicisi |
| Alan oluşturma | Yok |
| PDFium public API | **Widget oluşturamaz.** `FPDFAnnot_IsSupportedSubtype` (`fpdfsdk/fpdf_annot.cpp`) yalnız Circle, FileAttachment, FreeText, Highlight, Ink, Link, Popup, Square, Squiggly, Stamp, StrikeOut, Text, Underline kabul ediyor. AcroForm'a alan ekleyen fonksiyon yok. |
| PDFium ile değiştirme | Kısmen: `FPDFAnnot_SetRect`, `FPDFAnnot_SetFormFieldFlags`, `FPDFAnnot_SetStringValue`, `FPDFAnnot_SetFontColor`. `FPDFPage_RemoveAnnot` widget'ı sayfadan siler ama `/AcroForm /Fields`'te sarkan referans bırakır. |
| `lopdf` | 0.34, zaten bağımlılık; üretimde sanitization, redaksiyon, a11y ve prepress tarafından job/worker süreçlerinde kullanılıyor. `IncrementalDocument` artımlı yazım destekliyor. |

## 2. Spike sonuçları (2026-10-17, macOS arm64, yamalı PDFium 7961)

Geçici ignored test (kaldırıldı): `lopdf::IncrementalDocument` ile standart fixture'a bir
metin alanı ve bir checkbox eklendi. Her ikisi de kenar ve zemin çizen kendi `/AP`'lerine,
`/DA (/Helv 12 Tf 0 g)` ve `/MK` değerlerine sahipti. Alanlar sayfanın `/Annots`'una ve
`/AcroForm /Fields`'e eklenip artımlı kaydedildi.

| Kontrol | Sonuç |
|---|---|
| Orijinal baytlar önek olarak korundu mu | ✅ (3 293 → 4 775 bayt) |
| Faz 1 okuyucusu (pdfium-render) yeni alanları görüyor mu | ✅ `Text1` (Text, annot 11), `Check Box1` (Checkbox, annot 12, `Off`), normalize rect doğru |
| Faz 3 yazım yolu dolduruyor mu | ✅ `Text1` = "Yeni alan çalışıyor", `Check Box1` = `Yes` |
| Boş alan render'da görünüyor mu | ✅ kendi `/AP`'imizle gri kenar, beyaz zemin |
| Doldurulmuş alan | ✅ PDFium görünümü `/MK` kenar ve zemini koruyarak yeniden üretti; Türkçe doğru |

Sonuç: Yapı `lopdf` ile artımlı yazılır, değer ve görünüm Faz 3'ün PDFium yoluna kalır. İki
araç birbirinin çıktısını sorunsuz okuyor.

## 3. Mimari karar ve `lopdf` gerekçesi (AGENTS.md)

**Neden `lopdf`:** PDFium public API'si widget/alan oluşturmayı ve `/AcroForm /Fields`'i
değiştirmeyi desteklemiyor (bölüm 1). Alternatifler: ikinci bir PDF motoru (AGENTS.md yasaklıyor),
yamalı PDFium'a yeni public API eklemek (yüksek bakım maliyeti, upstream'de karşılığı yok) ya da
ham bayt düzenleme (güvensiz). `lopdf` burada **yalnız yapısal yazım** için kullanılır:
sözlük ekleme/değiştirme ve artımlı serileştirme. Render, metin ve geometri otoritesi PDFium'da
kalır: normalize rect ↔ user space dönüşümü PDFium'un `PageDisplayTransform`'u ile yapılır,
çıktı PDFium ile yeniden açılıp doğrulanır.

**Sınırlar (AGENTS.md ile uyum):**
- Yalnız job worker'da (`--run-job-worker`), session snapshot'ının **kopyası** üzerinde,
  `atomic_write_pdf` içinde çalışır. Ana Tauri sürecinde ya da aktif kullanıcı PDF yolunda
  `lopdf` açılmaz; yeni path-native akış yoktur.
- Şifreli belgeler reddedilir (`lopdf` şifre çözme kullanılmaz; credential job'a iletilmez).
- Mutasyon `MutationRecipe` → `mutate_isolated` yolundan geçer: generation kontrolü, digest,
  recovery ve atomic commit mevcut altyapıdan gelir.

**Güvenlik değerlendirmesi:**
- Güvenilmeyen PDF ayrıştırma, çökmesi ana süreci etkilemeyen, kaynak sınırlı ve tek komutluk
  job worker sürecinde yapılır (sanitization ile aynı model).
- Girdi boyutu sınırlanır (`lopdf` tüm dosyayı belleğe alır): üst sınır, PDFium'un zaten açtığı
  snapshot boyutuyla aynı politika. Sınır aşılırsa preflight hatası.
- Alan ağacı yürüyüşü (`/Parent`, `/Kids`) döngüye karşı ziyaret kümesi ve derinlik sınırıyla
  yapılır. Nesne ve alan sayısı sınırlıdır.
- Kullanıcı girdisi (alan adı, ipucu, seçenekler) yalnız PDF string nesnesi olarak yazılır;
  içerik akışına yalnız kendi ürettiğimiz sabit görünüm operatörleri girer, kullanıcı metni
  görünüm akışına yazılmaz (değer görünümü PDFium'un işi). Alan adında `.` yasaktır (hiyerarşi
  ayırıcısı); uzunluk sınırlıdır.
- Çıktı doğrulaması: PDFium ile yeniden açılır; beklenen alanlar Faz 1 okuyucusuyla, beklenen
  ad, tür, rect ve bayraklarla bulunmalıdır. Önek korunmalıdır (artımlı).
- Doğrudan testler: her işlem için birim testi, bozuk/döngülü alan ağacı, şifreli girdi, sınır
  aşımı ve PDFium geri okuma testleri.

## 4. Etkilenecek dosyalar

**Rust**
- `src-tauri/src/forms/author.rs` *(yeni)*: işlem modeli, istek doğrulaması, `lopdf` artımlı
  yazım, görünüm akışı üretimi, PDFium ile doğrulama.
- `src-tauri/src/forms/test_support.rs`: radio grubu, şifreli ve döngülü ağaç fixture'ları.
- `src-tauri/src/job_worker.rs`: `MutationRecipe::AuthorFormFields { ops }`.
- `src-tauri/src/document_session.rs`, `lib.rs`: `author_session_form_fields` komutu.

**Frontend**
- `src/components/FormDesignLayer.svelte` *(yeni)*: tasarım modunda alan çizme, seçme,
  taşıma/boyutlandırma tutamaçları, silme.
- `src/components/FormFieldProperties.svelte` *(yeni)*: özellik paneli.
- Araç çubuğu: "Form tasarla" modu ve alan türü seçimi; `featureRegistry.js` yeni
  `form_authoring` kapısı (`experimental`).
- `services/backend/contracts.js`, `session.js`, `pdfState.js`: sözleşme ve korunan sarmalayıcı.

**Dokümantasyon**: bu plan, `feature-matrix.md`, `pdfium-worker-isolation.md`.

## 5. Değişiklik adımları

### Faz A — Backend: yapısal işlemler (job worker)

İşlem modeli (bir istek birden çok işlem taşıyabilir; tümü tek artımlı güncelleme):

```rust
enum FormAuthorOp {
    Add { page_index, normalized_rect, kind: NewFieldKind, name: Option<String> },
    Delete { page_index, annot_index, field_name },
    Move { page_index, annot_index, field_name, normalized_rect },
    SetProps { page_index, annot_index, field_name, props: FieldPropsPatch },
}
enum NewFieldKind { Text { multiline }, Checkbox, Radio { group, export }, Combo { options, editable }, List { options, multi } }
struct FieldPropsPatch { name, tooltip, required, read_only, max_len, options, multiline }  // hepsi Option
```

1. **Ekleme:** Acrobat ad kuralı (`Text1`, `Check Box1`, `Group1`, `Dropdown1`, `List Box1`),
   belgede benzersizlik denetimi. AcroForm yoksa oluşturulur (katalog artımlı klonlanır);
   `/DR`'de `/Helv` (ve checkbox için `/ZaDb`) yoksa eklenir. `/DA (/Helv 12 Tf 0 g)`, `/MK`
   (gri kenar, beyaz zemin), radio/checkbox için on/off görünüm akışları (işaret yollarla
   çizilir, font gerekmez), metin/seçim için kenar+zemin akışı. Radio: aynı grup adı varsa
   mevcut alanın `/Kids`'ine eklenir.
2. **Silme:** widget sayfanın `/Annots`'undan, alan `/AcroForm /Fields`'ten (ya da
   üst alanın `/Kids`'inden) çıkarılır; son widget giderse üst alan da kalkar.
3. **Taşıma/boyutlandırma:** `/Rect` güncellenir; kendi ürettiğimiz kenar/zemin görünümü yeni
   boyutla yeniden üretilir. Değeri olan metin alanında görünüm PDFium'a yeniden ürettirilir
   (açık soru, Faz A'da spike: değer aynıyken PDFium'u yeniden çizmeye zorlamanın yolu).
4. **Özellikler:** `/T` (yeniden adlandırma, benzersizlik ve `.` denetimi), `/TU`, `/Ff`
   bitleri (doğru ISO 32000 bitleriyle; pdfium-render'ın kaymış sabitleri kullanılmaz),
   `/MaxLen`, `/Opt`.
5. **İsim-indeks doğrulaması:** Faz 3 ile aynı ilke; `annot_index` ile `field_name`
   eşleşmezse istek reddedilir.
6. **Doğrulama:** `atomic_write_pdf` doğrulama adımı PDFium ile yeniden açar; eklenen,
   taşınan ve değişen alanları Faz 1 okuyucusuyla, silinenlerin yokluğunu denetler. Önek
   korunmalıdır.
7. **İmzalar:** yazım artımlıdır, imzalı baytlar korunur. Ancak alan eklemek ya da silmek
   DocMDP P=2'nin izin verdiği değişikliklerden değildir. Frontend, imzalı belgede ayrı bir
   uyarı gösterir ("imzalar korunur ama alan değişiklikleri imzanın izin verdiği
   değişikliklerden değildir").

#### Faz A sonuçları (2026-10-17)

Uygulandı: `src-tauri/src/forms/author.rs`: `FormAuthorOp` (`add` / `delete` / `move` /
`set_props`, JSON `{ op, pageIndex, … }`), `validate_request`, `author_form_fields_report`
(`atomic_write_pdf`), `MutationRecipe::AuthorFormFields`, `author_session_form_fields`
(`mutate_isolated`). Frontend sözleşmesi Faz B'de eklendi.

- **Yazım:** `lopdf::IncrementalDocument`. Değişen nesneler (sayfa, AcroForm, üst alan,
  `/Annots`/`/Fields`/`/Kids` dizileri) yeni revizyona kopyalanır. Referanslı ve satır içi
  sözlük/diziler desteklenir. Kayıttan sonra çıktının orijinal baytlarla başladığı
  denetlenir.
- **Ekleme:** metin (çok satırlı), checkbox, radio (aynı grup adına katılır, yoksa üst alan
  oluşturulur), açılır liste (düzenlenebilir), liste kutusu (çoklu seçim). Acrobat varsayılan
  adları (`Text1`, `Check Box1`, `Dropdown1`, `List Box1`), ad çakışması reddi. AcroForm yoksa
  oluşturulur; `/DR`'ye `/Helv` ve `/ZaDb` eklenir. Görünüm akışları: beyaz zemin + gri kenar;
  checkbox ✓ ve radio çember/nokta yollarla çizilir (font gerekmez).
- **Silme:** widget sayfadan, alan `/Fields`'ten ya da üst alanın `/Kids`'inden; son çocuk
  giderse üst alan da kalkar.
- **Taşıma:** yalnız `/Rect`; görünüm akışı PDF kuralıyla (BBox → Rect) yeni dikdörtgene
  ölçeklenir. Değerli metin alanı boyutlandırılırsa metin bir sonraki doldurmaya kadar
  gerilmiş görünebilir (bilinen sınır).
- **Özellikler:** ad (aynı hiyerarşide, çakışma ve `.` reddi), ipucu, zorunlu, salt okunur,
  çok satırlı (yalnız metin), `MaxLen` (yalnız metin, 0 kaldırır), seçenekler (yalnız seçim).
  `/Ff` bitleri ISO 32000'e göre yazılıyor.
- **Hedefleme:** `annot_index` PDFium'un annotation sırasıyla aynı (`/Annots` dizi indeksi);
  tüm hedefler işlemler uygulanmadan önce, orijinal sıraya göre çözülüyor ve tam nitelikli
  adla doğrulanıyor. Satır içi annotation sözlükleri reddediliyor.
- **Güvenlik sınırları:** şifreli girdi (credential ya da `lopdf` `is_encrypted`) reddedilir;
  256 MiB girdi sınırı; alan ağacı yürüyüşünde ziyaret kümesi, 64 derinlik ve 100 000 düğüm
  sınırı; `/Parent` döngüsü hata verir.
- **Doğrulama:** `atomic_write_pdf`'in doğrulama adımı PDFium ile yeniden açar; sayfa başına
  form widget sayısını ve eklenen/taşınan/değişen alanları (ad, tür, rect, bayraklar,
  seçenekler) Faz 1 okuyucusuyla denetler.

Testler: `forms::author::tests` (11): her türün eklenip PDFium ile okunması ve Faz 3 yoluyla
doldurulması, varsayılan adlar ve çakışma, silme (radio grubunun son widget'ı ve `/Fields`
temizliği), taşıma, özellikler (MaxLen'in doldurmada uygulanması dahil), isim-indeks,
AcroForm'suz belge, şifreli girdi ve döngülü ağaç, imzalı belgede önek, istek doğrulaması,
JSON biçimi. `job_worker::tests::author_form_fields_mutation_round_trips_through_job_worker_dispatch`.
Görsel kontrol: PDFKit (CoreGraphics) oluşturulan ve doldurulan alanları doğru çiziyor.

**Bu sırada bulunan kritik hata (form doldurmayı etkiliyordu):** PDFium'un artımlı kaydı,
xref stream kullanan kaynaklarda güncellemenin xref stream nesnesini `/Type /XRef` ve `endobj`
olmadan yazıyor; CoreGraphics (Preview, PDFKit) bu dosyaları açmıyordu. `forms::fill` artık
artımlı kayıttan sonra bu nesneyi onarıyor (ayrı commit; ayrıntı `form-filling-plan.md`).

### Faz B — Frontend: tasarım modu

1. Araç çubuğunda "Form tasarla" modu; açıkken `FormLayer` (doldurma) yerine
   `FormDesignLayer` görünür.
2. Alan türü seç → sayfada sürükleyerek dikdörtgen çiz → `Add` işlemi hemen gönderilir.
   Geometri AnnotationLayer'ın normalize uzay yardımcılarıyla aynıdır.
3. Mevcut alana tıklama onu seçer: taşıma (sürükle), köşe tutamaçlarıyla boyutlandırma,
   Delete tuşu ve silme düğmesi. Bırakınca `Move` gönderilir.
4. Özellik paneli: ad, ipucu, zorunlu, salt okunur, çok satırlı, en fazla karakter, seçenek
   listesi. Değişiklik odak kaybında `SetProps` olarak gönderilir.
5. Her işlem bir mutasyondur (yeni generation); stale-result koruması Faz 2–3 ile aynı.

#### Faz B sonuçları (2026-10-18)

Uygulandı:

- **Sözleşme:** `contracts.js`'te `authorSessionFormFields` (`newFormField`,
  `formFieldPropsPatch`, `formAuthorOp`; op başına zorunlu ve izinli alanlar, tür başına
  izinli opsiyonlar), `session.js`, `pdfState.authorFormFields` (`form_authoring` kapısı;
  `featureRegistry.js`'te `experimental`).
- **Durum:** `stores/formDesignState.svelte.js` context ile paylaşılır: seçim, `busy`, hata.
  Her işlem önce `ensureSignedFormAuthoringAccepted` (imzalı belgede DocMDP uyarısı; red hata
  sayılmaz), sonra mutasyon. Başarıda yeni anlık görüntü sayfaya iletilir ve seçim, sayfa yeni
  generation ile yeniden okununca ada göre (eklemede sayfanın en yüksek `annot_index`'li
  widget'ı) yeniden kurulur. Eski generation'a ait seçim temizlenir.
- **Araç çubuğu:** `MarkupToolbar`'da form araçları (seç/taşı, metin, onay kutusu, radio,
  açılır liste, liste kutusu); "Form tasarla" ayrı bir mod değil, form aracı seçmek modu açar.
  Form aracı seçiliyken annotation denetimleri gizlenir, `FormFieldProperties` görünür ve
  `AnnotationLayer` çizim yapmaz.
- **Katman:** `FormDesignLayer` form aracı seçiliyken `FormLayer`'ın yerine geçer. Sürükleyerek
  çizim ya da tıklamayla varsayılan boyut (metin 180×22 pt, onay kutusu/radio 14×14, açılır
  liste 150×22, liste 150×60). Radio: seçili radio'nun grubuna katılır, yoksa ilk boş
  `GroupN`; export `ChoiceN`. Seçili alanı sürükleyerek taşıma, sağ-alt tutamaçla
  boyutlandırma (ikisi de sayfa içinde tutulur), Delete/Backspace ile silme (metin girişindeyken
  yok sayılır). Geometri `clientPointToLayerNormalized` ile, viewer rotation dahil.
- **Özellik paneli:** ad (tam adın son parçası; Enter ya da odak kaybı), ipucu (yalnız
  değiştirilirse), zorunlu, salt okunur, çok satırlı ve en fazla karakter (metin), seçenekler
  (açılır liste/liste; satır başına bir seçenek), sil düğmesi; "Kaydediliyor…" ve hata metni.

Testler: `formDesignState.test.js` (op biçimleri, yeniden seçim isteği, hata ve imza reddi),
`FormDesignLayer.test.js` (sürükleyerek ekleme, tıklamayla radio varsayılanları, seç-taşı-
boyutlandır-Delete, eklemeden sonra yeni widget'ın seçilmesi, boş alana tıklamayla seçimin
kalkması), `FormFieldProperties.test.js`, `client.test.js` sözleşme testi, AnnotationLayer'ın
form araçlarında çizmemesi, `uiFeatureWiring.test.js`. Görsel kontrol: Tauri `invoke`'u taklit
eden tarayıcı sayfasında (bellekte widget listesi) tüm hareketler denendi.

Bilinen sınırlar: yerel Tauri penceresinde gerçek PDF ile uçtan uca denenmedi; değerli metin
alanı boyutlandırılınca görünüm bir sonraki doldurmaya kadar gerilmiş görünebilir (Faz A);
geri alma yok; çoklu seçim ve klavyeyle taşıma yok.

### Otomatik alan algılama (2026-11-03)

PdfCraft 0.16.1 `crates/forms/src/detect.rs` (MIT OR Apache-2.0) `src-tauri/src/forms/detect.rs`
olarak taşındı. Algılama saf bir fonksiyondur: sayfanın kelimeleri ve çizilmiş şekilleri
üzerinde alt çizgi dizilerini, 40 pt'den uzun yatay çizgileri, içine yazılacak boş kutuları,
birbirine değen eşit hücre sıralarını (comb) ve küçük kareleri (onay kutusu) bulur, mevcut
widget'larla örtüşenleri atar ve her alanı solundaki (onay kutusunda sağındaki, yoksa
üstündeki) etiketle adlandırır. PdfCraft'ın içerik akışı ayrıştırıcısının yerine girdi PDFium'dan
okunur: kelimeler `worker::pdfium::for_each_word_breaking` ile (alt çizgi dizileri ayrı kelime),
şekiller path nesnelerinin segmentlerinden, nesne matrisi ve form XObject matrisleriyle user
space'e çevrilerek. Okunan nesne, kelime ve şekil sayısı sınırlıdır.

PdfCraft yalnız tek parça dikdörtgen yolları kutu sayar; Word ve LibreOffice ise tablo
kenarlıklarını ayrı çizgiler olarak çizer (her kenarlık ayrı bir path, köşelerde kenar kalınlığı
kadar taşar). Bu yüzden ek olarak yatay ve dikey çizgiler (dar dolgulu dikdörtgenler ve
dikdörtgen kenarları dahil) birleştirilip en küçük kapalı hücreler kurulur (`cells_from_lines`,
1,5 pt köşe toleransı, adım sınırlı); bu hücrelerin kenarları artık çizgi alanı üretmez
(`trim_edges`). Comb hücrelerinin genişliği 1 pt'ye kadar farklı olabilir (Writer'da ilk ve son
hücre dış kenarlık kadar geniştir) ve alt çizgi alanı hemen üstündeki kutuya taşmaz. Form
olmayan belgelerde tablo kenarlıkları artık alan üretmediği için yanlış alarmlar da azaldı
(yönetmelik 18 → 0, ders programı 66 → 57).

`detect_session_form_fields` → `MutationRecipe::DetectFormFields { pages }` →
`forms::author::detect_form_fields_report`: PDFium sayfaları okur, `lopdf` yapıdaki alan
adlarına karşı tekil adlarla bütün alanları tek artımlı yazımda ekler, çıktı PDFium ile
doğrulanır (beklenen widget sayısı, ad, tür ve dikdörtgen). Algılanan alanların kendi kenarı ve
zemini yoktur (`/MK` boş, `/BS` yok, görünüm yalnız `/Tx BMC EMC` ya da onay işareti): basılı
form görünür kalır. Hücre sıraları comb bayrağı ve hücre sayısı kadar `/MaxLen` alır; 30 pt'den
yüksek metin alanları çok satırlıdır. Hiç alan bulunmazsa belge değişmez ve preflight hatası
döner. Bir istekte en fazla 2000 alan eklenir; sayfa başına widget sınırı aşılmaz.

Arayüz: form araçlarının yanındaki "Alanları otomatik algıla" düğmesi bütün sayfalarda çalışır;
işlem tek geri alınabilir adımdır ("Form alanı algılama").

Uygulama içinde denendi (2026-11-03): çizimli bir formda 10 alan (alt çizgi, çizgi, üç tarih
hücresi grubu, onay kutuları, posta kodu comb'u), LibreOffice Writer tablosuyla yapılmış Türkçe
formda 6 alan (11 hücreli T.C. Kimlik No comb'u ve çok satırlı adres dahil); form katmanından
doldurma, ikinci algılamanın "bulunamadı" demesi ve ⌘Z ile geri alma çalıştı.

Taranmış sayfalar (2026-11-04): PdfCraft 0.16.1 `forms/src/detect/raster.rs` ve
`engine/src/scan_fields.rs` taşındı (`src-tauri/src/forms/detect/raster.rs`). Çizilmiş şekli
olmayan ve resimleri sayfanın en az yarısını kaplayan sayfa taranmış sayılır; PDFium sayfayı job
worker'da görüntülendiği gibi (`/Rotate` ve CropBox uygulanmış) 2 px/pt'de çizer (en uzun kenar
3000 px, en çok 12 milyon piksel). Mürekkep yerel ortalamaya göre ayrılır, düz çizgiler ve
çizgilerin kapattığı kâğıt alanları (içinde küçük etiket olan kutularda boş bant) okunur.
Algılama, yazı yönü düz olsun diye görünen sayfa düzleminde yapılır ve alanlar user space'e
geri çevrilir; yana yatık saklanıp `/Rotate` ile düzeltilmiş tarama da doğru yere alan alır.
Etiketler sayfanın metninden (önceden OCR yapılmışsa onun katmanından) gelir; metin yoksa
alanlar varsayılan adları alır (Text1, Check Box1, …). PdfCraft'ın aksine metin tanıma
çalıştırılmaz. Bir istekte en çok 60 taranmış sayfa çizilir (debug'da sayfa başına yaklaşık
0,45 sn); fazlasında belge değişmez ve hata gösterilir. Çizgi alanı da alt çizgi alanı gibi
hemen üstündeki kutunun alt kenarında durur (taranmış Writer formunda "Bölüm"/"Sınıf" çizgileri
adres kutusuna taşıyıp atılıyordu).

Uygulama içinde denendi (2026-11-04): 200 dpi taranmış İngilizce formda 10 alan, taranmış
Türkçe Writer formunda 6 alan (11 hücreli T.C. Kimlik No comb'u ve çok satırlı adres dahil);
form katmanından Türkçe değer, onay işareti ve comb rakamlarıyla doldurma ve ikinci algılamanın
"bulunamadı" demesi çalıştı. Taramada metin katmanı olmadığı için adlar varsayılandır.

Taşınmayanlar ve sınırlar: döndürülmüş sayfada alanın `/MK /R` ile döndürülmesi (alan doğru
yerde, ama yazı sayfayla birlikte dönmez), etiket için metin tanıma, algılanan alanları
eklemeden önce gösterme. 60 pt'den yüksek kutular (PdfCraft sınırı) çerçeve sayılır ve alan
almaz.

### Faz C — Gelişmiş form yazarlığı (2026-12-23)

Uygulandı:

- **Yeni alan türleri:** `PushButton` (`form-button`, `/FT /Btn` + `1<<16`, `/MK /CA` başlık, `/AP /N` yalnızca kutu çizer ve kullanıcı metnini içerik akışına sokmaz), `Signature` (`form-signature`, imzasız `/FT /Sig` yer tutucu, `/V` yazılmaz ve `FormInfo.signature_count` artmaz), `Date` (`form-date`, `/FT /Tx` + `forms::af::format_js(&Format::Date)` ile üretilen `/AA /F` `AFDate_FormatEx` ve `/AA /K` `AFDate_KeystrokeEx`; mevcut `forms/fill.rs` ve `forms/af.rs` ile JS motoru olmadan çalışır).
- **Görünüm (Appearance) ve okuma modeli:** `FieldAppearancePatch` (`borderColor`, `fillColor`, `borderWidth`, `borderStyle`, `fontFamily` (`Helv`/`TiRo`/`Cour`), `fontSize` (`0` = Otomatik veya `4..=72`), `textColor`). Değerli metin/seçim alanlarında kullanıcı metni içerik akışına yazılmaz; `/AP` kaldırılarak PDFium'un güncel `/DA`/`/MK`/`/BS` ile yeniden sentezlemesi sağlanır.
- **Worker-only `lopdf` yapısal geri okuma gerekçesi (AGENTS.md):** PDFium public C API'si `/MK` (`/BC`, `/BG`, `/CA`, `/R`), `/BS` (`/W`, `/S`), kalıtılan `/DA`, `/TU`, `/MaxLen`, `/AA /F` tarih biçimi ve sayfa `/Tabs` değerini döndüremez. Render, geometri, widget listesi, `annot_index`, `kind`, değer, bayraklar ve yazım sonrası doğrulama PDFium otoritesinde kalır; yalnızca eksik yapısal anahtarlar izole viewer worker sürecindeki mevcut bounded `WorkerDocument::accessibility_document()` (64 MiB sınırı, credential-aware) ile zenginleştirilir ve okunamayan/büyük belgelerde zarifçe `None` döner. Ana Tauri sürecinde hiçbir PDF ayrıştırması yapılmaz.
- **Sayfa ve düzenleme işlemleri:** `Duplicate` (tüm/tek/çift/özel aralık, en fazla 500 hedef sayfa, `unique` veya `linked` — Signature için `linked` reddedilir), `SetPageTabOrder` (`/Tabs`: `R`, `C`, `S`, `A`, `W` veya `null` ile kaldırma) + `get_session_page_tab_order`, `ReorderPageWidgets` (yalnız widget yuvalarını yerinde permüte eder; diğer annotation indeksleri korunur), çoklu seçim (Shift+tık ve marquee) + hizalama/dağıtma/boyut eşitleme (tek toplu `Move` mutasyonu; `MAX_AUTHOR_OPS = 200`).
- **Döndürülmüş sayfalar (`/MK /R`):** `Add`, `Duplicate` ve `detect_form_fields` etkin sayfa döndürmesini (`0/90/180/270`) `/MK /R` olarak yazar ve `/AP /N` `/BBox` + `/Matrix` dönüşümüyle görünümü dik çizer; `Move`/`SetProps` mevcut `/MK /R`'yi korur.
- **Frontend:** `MarkupToolbar`'da 3 yeni araç, `FormFieldProperties`'te `Genel` + `Görünüm` sekmeli açılır panel, `Çoğalt`, `Hizala / Dağıt` ve `Sekme sırası` açılır panelleri, `FormDesignLayer`'da çoklu seçim + marquee + toplu sürükleme/silme, `FormLayer`'da Tarih ipucu/placeholder ile pasif `PushButton` ve `Signature` yer tutucuları.

## 6. Mimari riskler

| Risk | Önlem |
|---|---|
| `lopdf`'in ayrıştıramadığı gerçek dünya PDF'leri (bozuk xref, olağandışı yapılar) | Hata açık mesajla döner, belge değişmez. Spike sınırlı fixture'larla yapıldı; Faz A'da `tests/fixtures/pdf` ve perf fixture'larıyla ayrıştırma taraması |
| Object stream / xref stream içeren belgelerde `IncrementalDocument` | Faz A'da xref-stream'li fixture ile test; çıktı PDFium doğrulamasından geçmezse reddedilir |
| İki yazarın (lopdf yapı, PDFium değer) aynı nesneyi farklı yorumlaması | Her işlem sonrası PDFium geri okuması zorunlu; fill testleri yeni alanlar üzerinde de koşar |
| Taşıma sonrası değerli metin alanında eski boyutlu görünüm | Faz A spike'ı; çözülemezse taşıma sonrası `/AP` kaldırılıp `NeedAppearances` yerine PDFium ile yeniden yazım |
| DocMDP izinleri | Uyarı; karar kullanıcıda |
| Ad çakışması / hiyerarşik adlar | Benzersizlik ve `.` denetimi backend'de |

## 7. Regresyon riskleri

- Faz 3 doldurma yolunun yeni alanlarda da çalışması: ortak fixture'larla test.
- `FormLayer` ile `FormDesignLayer`'ın aynı anda olay yakalaması: mod tek kaynaktan.
- Feature kapısı açılmadan UI görünmemeli.

## 8. Gerekli testler

- Rust: her işlem türü için ekle → PDFium ile oku → doldur; silme sonrası `/Fields` ve
  `/Annots` tutarlılığı; yeniden adlandırma çakışması; `.` ve uzun ad reddi; isim-indeks
  uyuşmazlığı; şifreli girdi reddi; döngülü `/Parent` ağacı; önek korunması; imzalı fixture'da
  imza içeriğinin değişmemesi; xref-stream'li girdi.
- Job worker dağıtım testi (JSON).
- Vitest: tasarım katmanı (çizim → doğru normalize rect ve istek), seçim/taşıma/boyutlandırma,
  özellik paneli, sözleşme doğrulaması.
- Tarayıcı harness'i ile görsel kontrol; yerel Tauri penceresi (kullanıcı).

## 9. Kabul kriterleri

1. Beş alan türü sayfaya çizilerek eklenebilir; eklenen alan hemen görünür (kendi görünüm
   akışıyla) ve doldurma modunda doldurulabilir.
2. Alan taşınabilir, boyutlandırılabilir, silinebilir; özellikleri değiştirilebilir.
3. Tüm yazımlar artımlıdır; imzalı belgede imza içeriği korunur ve kullanıcı uyarılır.
4. `lopdf` yalnız job worker'da, snapshot kopyası üzerinde çalışır; ana süreçte yeni PDF
   ayrıştırma yoktur.
5. Yeni bağımlılık yoktur; `cargo test`, `clippy`, `vitest` geçer.

## 10. Kapsam dışı

- Sayı/yüzde/özel maske/hesaplama yazım arayüzü (mevcut `forms/af.rs` doldurma sırasında çalıştırır).
- Tam JavaScript motoru (kasıtlı olarak kapsam dışı).
- XFA formları.
