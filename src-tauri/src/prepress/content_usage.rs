//! Bounded, cycle-safe, cancellation-checked PDF content-stream usage scanner for
//! `print-resource-inspection/2`.
//!
//! Resolves active content-stream usage of color spaces (`g`/`G`/`rg`/`RG`/`k`/`K`/
//! `cs`/`CS`/`sc`/`SC`/`scn`/`SCN`, `BI` inline images, `Do` images, `sh` shadings,
//! and default painting), spot/Separation/DeviceN/NChannel color spaces, transparency/
//! overprint resources (`gs` ExtGState, invoked Form `/Group /S /Transparency`, page
//! `/Group /S /Transparency`, invoked Image `/SMask`/`/Mask`), and fonts (`Tf` +
//! text-painting operators `Tj`/`TJ`/`'`/`"`), including bounded recursion into
//! `Do`-invoked Form XObjects and `scn`/`SCN`-invoked Tiling/Shading Patterns.
//!
//! Fail-closed: any stream decompression failure (including FlateDecode bomb protection),
//! strict content parse error, recursion/invocation/operator/byte/time limit, or Form
//! cycle marks the affected page (or remaining pages on global limits) incomplete so
//! unconfirmed definitions receive `usage_incomplete` instead of `defined_not_observed_used`.

use super::{
    color_space_family, ext_g_state_key, font_key, normalize_color_space_name, object_id_string,
    object_name, page_group_transparency_key, pdf_name, resource_scope_key,
    xobject_transparency_key, InspectionScanner, MutableColorSpace, PrepressCancellation,
    MAX_COLOR_SPACES, MAX_INSPECTION_PAGES, MAX_TRAVERSAL_DEPTH,
};
use crate::document_session::SessionJobOperationError;
use lopdf::content::Content;
use lopdf::{Dictionary, Object, ObjectId, Stream};
use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

pub(super) const MAX_CONTENT_STREAM_BYTES_PER_STREAM: usize = 8 * 1024 * 1024;
pub(super) const MAX_TOTAL_CONTENT_STREAM_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_CONTENT_STREAMS_TOTAL: usize = 20_000;
pub(super) const MAX_CONTENT_OPERATORS_PER_STREAM: usize = 250_000;
pub(super) const MAX_TOTAL_CONTENT_OPERATORS: usize = 2_000_000;
pub(super) const MAX_FORM_RECURSION_DEPTH: usize = 16;
pub(super) const MAX_FORM_INVOCATIONS_PER_PAGE: usize = 500;
pub(super) const MAX_TOTAL_FORM_INVOCATIONS: usize = 5_000;
pub(super) const MAX_GRAPHICS_STATE_DEPTH: usize = 128;
pub(super) const MAX_CONTENT_SCAN_DURATION_MS: u64 = 15_000;
const MAX_INLINE_IMAGE_HEADER_BYTES: usize = 64 * 1024;
const CANCEL_CHECK_OPERATOR_INTERVAL: usize = 256;

#[derive(Clone, Copy, Debug)]
pub(super) struct ContentUsageBudgets {
    pub(super) max_stream_bytes: usize,
    pub(super) max_total_stream_bytes: usize,
    pub(super) max_streams_total: usize,
    pub(super) max_operators_per_stream: usize,
    pub(super) max_total_operators: usize,
    pub(super) max_form_depth: usize,
    pub(super) max_form_invocations_per_page: usize,
    pub(super) max_total_form_invocations: usize,
    pub(super) max_graphics_state_depth: usize,
    pub(super) max_duration_ms: u64,
}

impl Default for ContentUsageBudgets {
    fn default() -> Self {
        Self {
            max_stream_bytes: MAX_CONTENT_STREAM_BYTES_PER_STREAM,
            max_total_stream_bytes: MAX_TOTAL_CONTENT_STREAM_BYTES,
            max_streams_total: MAX_CONTENT_STREAMS_TOTAL,
            max_operators_per_stream: MAX_CONTENT_OPERATORS_PER_STREAM,
            max_total_operators: MAX_TOTAL_CONTENT_OPERATORS,
            max_form_depth: MAX_FORM_RECURSION_DEPTH,
            max_form_invocations_per_page: MAX_FORM_INVOCATIONS_PER_PAGE,
            max_total_form_invocations: MAX_TOTAL_FORM_INVOCATIONS,
            max_graphics_state_depth: MAX_GRAPHICS_STATE_DEPTH,
            max_duration_ms: MAX_CONTENT_SCAN_DURATION_MS,
        }
    }
}

#[derive(Default, Debug)]
pub(super) struct ContentUsageStats {
    pub(super) streams_inspected: usize,
    pub(super) operators_inspected: usize,
    pub(super) form_invocations: usize,
    pub(super) inline_images: usize,
    pub(super) incomplete_pages: BTreeSet<u32>,
    pub(super) globally_incomplete: bool,
}

impl ContentUsageStats {
    pub(super) fn is_incomplete(&self) -> bool {
        self.globally_incomplete || !self.incomplete_pages.is_empty()
    }

    pub(super) fn page_incomplete(&self, page_index: u32) -> bool {
        self.globally_incomplete || self.incomplete_pages.contains(&page_index)
    }
}

#[derive(Clone, Debug)]
enum ActiveColorSpace {
    DefaultGray,
    Implicit {
        family: String,
        is_pattern: bool,
    },
    Resolved {
        key: String,
        base_keys: Vec<String>,
        is_pattern: bool,
    },
}

#[derive(Clone, Debug)]
struct GraphicsState {
    stroke_cs: ActiveColorSpace,
    fill_cs: ActiveColorSpace,
    stroke_cs_pending: bool,
    fill_cs_pending: bool,
    current_font: Option<String>,
    text_rendering_mode: i64,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            stroke_cs: ActiveColorSpace::DefaultGray,
            fill_cs: ActiveColorSpace::DefaultGray,
            stroke_cs_pending: false,
            fill_cs_pending: false,
            current_font: None,
            text_rendering_mode: 0,
        }
    }
}

struct ResourceContext {
    dictionary: Dictionary,
    scope: String,
}

struct UsageWalker<'a, 'b> {
    scanner: &'b mut InspectionScanner<'a>,
    budgets: ContentUsageBudgets,
    started_at: Instant,
    stats: ContentUsageStats,
    total_stream_bytes: usize,
    page_form_invocations: usize,
    active_nested_streams: HashSet<ObjectId>,
}

pub(super) fn scan_document_content_usage<'a>(
    scanner: &mut InspectionScanner<'a>,
    budgets: ContentUsageBudgets,
) -> Result<ContentUsageStats, SessionJobOperationError> {
    let mut walker = UsageWalker {
        scanner,
        budgets,
        started_at: Instant::now(),
        stats: ContentUsageStats::default(),
        total_stream_bytes: 0,
        page_form_invocations: 0,
        active_nested_streams: HashSet::new(),
    };
    walker.run()?;
    Ok(walker.stats)
}

impl<'a, 'b> UsageWalker<'a, 'b> {
    fn cancellation(&self) -> PrepressCancellation<'a> {
        self.scanner.cancellation
    }

    fn check_time_and_cancel(&mut self) -> Result<bool, SessionJobOperationError> {
        self.cancellation().check()?;
        if self.started_at.elapsed().as_millis() > u128::from(self.budgets.max_duration_ms) {
            if !self.stats.globally_incomplete {
                self.stats.globally_incomplete = true;
                self.scanner.truncated = true;
                self.scanner
                    .warning("Content-stream usage scan time budget exceeded");
            }
            return Ok(false);
        }
        Ok(true)
    }

    fn mark_page_incomplete(&mut self, page_index: u32, warning: impl Into<String>) {
        self.stats.incomplete_pages.insert(page_index);
        self.scanner.warning(warning);
    }

    fn mark_global_limit(&mut self, warning: impl Into<String>) {
        if !self.stats.globally_incomplete {
            self.stats.globally_incomplete = true;
            self.scanner.truncated = true;
            self.scanner.warning(warning);
        }
    }

    fn run(&mut self) -> Result<(), SessionJobOperationError> {
        let pages = self.scanner.document.get_pages();
        for (ordinal, page_id) in pages.values().copied().enumerate() {
            if !self.check_time_and_cancel()? {
                break;
            }
            if ordinal >= MAX_INSPECTION_PAGES {
                self.mark_global_limit("Content-stream page inspection limit exceeded");
                break;
            }
            let page_index = u32::try_from(ordinal).unwrap_or(u32::MAX);
            self.page_form_invocations = 0;
            self.active_nested_streams.clear();

            let Some(resources) = self.page_resources(page_id, page_index) else {
                continue;
            };
            let Some(content_bytes) = self.collect_page_content_bytes(page_id, page_index)? else {
                continue;
            };
            if content_bytes.is_empty() {
                continue;
            }
            let mut initial_state = GraphicsState::default();
            let painted = self.walk_stream_bytes(
                &content_bytes,
                &resources,
                page_index,
                0,
                &mut initial_state,
            )?;
            if painted {
                let page_group_key = page_group_transparency_key(page_id);
                self.scanner
                    .record_transparency_usage(&page_group_key, page_index);
            }
            if self.stats.globally_incomplete {
                break;
            }
        }
        Ok(())
    }

    fn page_resources(&mut self, page_id: ObjectId, page_index: u32) -> Option<ResourceContext> {
        match self
            .scanner
            .find_inherited_with_owner(page_id, b"Resources")
        {
            Ok(Some((resources, _source, owner_id))) => {
                match self.scanner.resolve_object(resources) {
                    Ok((Object::Dictionary(dictionary), res_id)) => {
                        let scope = resource_scope_key(
                            res_id,
                            &format!("owner:{} {}", owner_id.0, owner_id.1),
                        );
                        Some(ResourceContext { dictionary, scope })
                    }
                    Ok((_, _)) => {
                        self.mark_page_incomplete(
                            page_index,
                            format!(
                                "Page {page_index} Resources is not a dictionary for usage scan"
                            ),
                        );
                        None
                    }
                    Err(error) => {
                        self.mark_page_incomplete(
                            page_index,
                            format!(
                                "Page {page_index} Resources unavailable for usage scan: {error}"
                            ),
                        );
                        None
                    }
                }
            }
            Ok(None) => Some(ResourceContext {
                dictionary: Dictionary::new(),
                scope: format!("owner:{} {}", page_id.0, page_id.1),
            }),
            Err(error) => {
                self.mark_page_incomplete(
                    page_index,
                    format!("Page {page_index} inherited Resources error: {error}"),
                );
                None
            }
        }
    }

    fn collect_page_content_bytes(
        &mut self,
        page_id: ObjectId,
        page_index: u32,
    ) -> Result<Option<Vec<u8>>, SessionJobOperationError> {
        let Ok(page_dict) = self.scanner.document.get_dictionary(page_id) else {
            self.mark_page_incomplete(
                page_index,
                format!("Page {page_index} dictionary unavailable for content-stream scan"),
            );
            return Ok(None);
        };
        let Ok(contents) = page_dict.get(b"Contents") else {
            return Ok(Some(Vec::new()));
        };
        let (resolved, _) = match self.scanner.resolve_object(contents) {
            Ok(value) => value,
            Err(error) => {
                self.mark_page_incomplete(
                    page_index,
                    format!("Page {page_index} /Contents could not be resolved: {error}"),
                );
                return Ok(None);
            }
        };
        match resolved {
            Object::Stream(stream) => self.decode_single_stream(&stream, page_index, "page"),
            Object::Array(items) => {
                let mut combined = Vec::new();
                for item in items {
                    if !self.check_time_and_cancel()? {
                        return Ok(None);
                    }
                    let (entry, _) = match self.scanner.resolve_object(&item) {
                        Ok(value) => value,
                        Err(error) => {
                            self.mark_page_incomplete(
                                page_index,
                                format!("Page {page_index} /Contents array entry error: {error}"),
                            );
                            return Ok(None);
                        }
                    };
                    let Object::Stream(stream) = entry else {
                        self.mark_page_incomplete(
                            page_index,
                            format!("Page {page_index} /Contents array member is not a stream"),
                        );
                        return Ok(None);
                    };
                    let Some(part) = self.decode_single_stream(&stream, page_index, "page")? else {
                        return Ok(None);
                    };
                    if combined.len().saturating_add(part.len()).saturating_add(1)
                        > self.budgets.max_stream_bytes
                    {
                        self.scanner.truncated = true;
                        self.mark_page_incomplete(
                            page_index,
                            format!(
                                "Page {page_index} combined content stream exceeded per-stream byte limit"
                            ),
                        );
                        return Ok(None);
                    }
                    if !combined.is_empty() {
                        combined.push(b'\n');
                    }
                    combined.extend_from_slice(&part);
                }
                Ok(Some(combined))
            }
            Object::Null => Ok(Some(Vec::new())),
            _ => {
                self.mark_page_incomplete(
                    page_index,
                    format!("Page {page_index} /Contents is neither a stream nor an array"),
                );
                Ok(None)
            }
        }
    }

    fn decode_single_stream(
        &mut self,
        stream: &Stream,
        page_index: u32,
        context_label: &str,
    ) -> Result<Option<Vec<u8>>, SessionJobOperationError> {
        if !self.check_time_and_cancel()? {
            return Ok(None);
        }
        if self.stats.streams_inspected >= self.budgets.max_streams_total {
            self.mark_global_limit("Content-stream count limit exceeded");
            return Ok(None);
        }
        let remaining_total = self
            .budgets
            .max_total_stream_bytes
            .saturating_sub(self.total_stream_bytes);
        let limit = self.budgets.max_stream_bytes.min(remaining_total);
        if limit == 0 {
            self.mark_global_limit("Total decompressed content-stream byte limit exceeded");
            return Ok(None);
        }
        self.stats.streams_inspected = self.stats.streams_inspected.saturating_add(1);
        match stream.decompressed_content_with_limit(limit) {
            Ok(bytes) => {
                self.total_stream_bytes = self.total_stream_bytes.saturating_add(bytes.len());
                Ok(Some(bytes))
            }
            Err(_) => {
                self.scanner.truncated = true;
                self.mark_page_incomplete(
                    page_index,
                    format!(
                        "Page {page_index} {context_label} content stream could not be decoded within safe byte limit"
                    ),
                );
                Ok(None)
            }
        }
    }

    fn walk_stream_bytes(
        &mut self,
        bytes: &[u8],
        resources: &ResourceContext,
        page_index: u32,
        form_depth: usize,
        initial_state: &mut GraphicsState,
    ) -> Result<bool, SessionJobOperationError> {
        if bytes.is_empty() {
            return Ok(false);
        }
        let content = match Content::decode_strict(bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.mark_page_incomplete(
                    page_index,
                    format!(
                        "Page {page_index} content stream could not be strictly parsed; usage marked incomplete"
                    ),
                );
                return Ok(false);
            }
        };

        let mut stack = vec![initial_state.clone()];
        let mut painted = false;
        let mut stream_ops = 0usize;
        let mut bi_cursor = InlineImageCursor::new(bytes);

        for operation in content.operations {
            stream_ops += 1;
            if stream_ops.is_multiple_of(CANCEL_CHECK_OPERATOR_INTERVAL)
                && !self.check_time_and_cancel()?
            {
                return Ok(painted);
            }
            if stream_ops > self.budgets.max_operators_per_stream {
                self.scanner.truncated = true;
                self.mark_page_incomplete(
                    page_index,
                    format!("Page {page_index} content stream exceeded per-stream operator limit"),
                );
                return Ok(painted);
            }
            if self.stats.operators_inspected >= self.budgets.max_total_operators {
                self.mark_global_limit("Total content-stream operator limit exceeded");
                return Ok(painted);
            }
            self.stats.operators_inspected = self.stats.operators_inspected.saturating_add(1);

            match operation.operator.as_str() {
                "q" => {
                    if stack.len() >= self.budgets.max_graphics_state_depth {
                        self.scanner.truncated = true;
                        self.mark_page_incomplete(
                            page_index,
                            format!("Page {page_index} exceeded graphics state stack depth limit"),
                        );
                        return Ok(painted);
                    }
                    let top = stack.last().cloned().unwrap_or_default();
                    stack.push(top);
                }
                "Q" => {
                    if stack.len() > 1 {
                        stack.pop();
                    }
                }
                "g" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceGray", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.fill_cs = active;
                        state.fill_cs_pending = false;
                    }
                }
                "G" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceGray", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.stroke_cs = active;
                        state.stroke_cs_pending = false;
                    }
                }
                "rg" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceRGB", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.fill_cs = active;
                        state.fill_cs_pending = false;
                    }
                }
                "RG" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceRGB", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.stroke_cs = active;
                        state.stroke_cs_pending = false;
                    }
                }
                "k" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceCMYK", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.fill_cs = active;
                        state.fill_cs_pending = false;
                    }
                }
                "K" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceCMYK", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.stroke_cs = active;
                        state.stroke_cs_pending = false;
                    }
                }
                "cs" => {
                    if let Some(Object::Name(name)) = operation.operands.first() {
                        if let Some(active) =
                            self.resolve_color_space_operand(name, resources, page_index)
                        {
                            if let Some(state) = stack.last_mut() {
                                state.fill_cs = active;
                                state.fill_cs_pending = true;
                            }
                        }
                    }
                }
                "CS" => {
                    if let Some(Object::Name(name)) = operation.operands.first() {
                        if let Some(active) =
                            self.resolve_color_space_operand(name, resources, page_index)
                        {
                            if let Some(state) = stack.last_mut() {
                                state.stroke_cs = active;
                                state.stroke_cs_pending = true;
                            }
                        }
                    }
                }
                "sc" | "scn" => {
                    let active = stack
                        .last()
                        .map(|state| state.fill_cs.clone())
                        .unwrap_or(ActiveColorSpace::DefaultGray);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.fill_cs_pending = false;
                    }
                    if operation.operator == "scn" && is_pattern_cs(&active) {
                        if let Some(Object::Name(pattern_name)) = operation.operands.last() {
                            if self.handle_pattern_invocation(
                                pattern_name,
                                resources,
                                page_index,
                                form_depth,
                            )? {
                                painted = true;
                            }
                        }
                    }
                }
                "SC" | "SCN" => {
                    let active = stack
                        .last()
                        .map(|state| state.stroke_cs.clone())
                        .unwrap_or(ActiveColorSpace::DefaultGray);
                    self.record_active_color_space(&active, page_index);
                    if let Some(state) = stack.last_mut() {
                        state.stroke_cs_pending = false;
                    }
                    if operation.operator == "SCN" && is_pattern_cs(&active) {
                        if let Some(Object::Name(pattern_name)) = operation.operands.last() {
                            if self.handle_pattern_invocation(
                                pattern_name,
                                resources,
                                page_index,
                                form_depth,
                            )? {
                                painted = true;
                            }
                        }
                    }
                }
                "S" | "s" => {
                    painted = true;
                    if let Some(state) = stack.last_mut() {
                        self.record_paint_stroke(state, resources, page_index);
                    }
                }
                "f" | "F" | "f*" => {
                    painted = true;
                    if let Some(state) = stack.last_mut() {
                        self.record_paint_fill(state, resources, page_index);
                    }
                }
                "B" | "B*" | "b" | "b*" => {
                    painted = true;
                    if let Some(state) = stack.last_mut() {
                        self.record_paint_fill(state, resources, page_index);
                        self.record_paint_stroke(state, resources, page_index);
                    }
                }
                "Tr" => {
                    if let Some(Object::Integer(mode)) = operation.operands.first() {
                        if let Some(state) = stack.last_mut() {
                            state.text_rendering_mode = *mode;
                        }
                    }
                }
                "Tf" => {
                    if let Some(Object::Name(name)) = operation.operands.first() {
                        let resolved_font = self.resolve_font_operand(name, resources);
                        if let Some(state) = stack.last_mut() {
                            state.current_font = resolved_font;
                        }
                    }
                }
                "Tj" | "TJ" | "'" | "\"" => {
                    if text_operator_has_payload(operation.operator.as_str(), &operation.operands) {
                        painted = true;
                        let (font_key_opt, mode) = stack
                            .last()
                            .map(|state| (state.current_font.clone(), state.text_rendering_mode))
                            .unwrap_or((None, 0));
                        if let Some(font_key) = font_key_opt {
                            self.scanner.record_font_usage(&font_key, page_index);
                        }
                        if let Some(state) = stack.last_mut() {
                            // ISO 32000-1 Table 106: modes 0, 2, 4, 6 fill; modes 1, 2, 5, 6 stroke.
                            if matches!(mode, 0 | 2 | 4 | 6) {
                                self.record_paint_fill(state, resources, page_index);
                            }
                            if matches!(mode, 1 | 2 | 5 | 6) {
                                self.record_paint_stroke(state, resources, page_index);
                            }
                        }
                    }
                }
                "gs" => {
                    if let Some(Object::Name(name)) = operation.operands.first() {
                        let font_from_gs = self.handle_ext_g_state(name, resources, page_index);
                        if let Some(font_key) = font_from_gs {
                            if let Some(state) = stack.last_mut() {
                                state.current_font = Some(font_key);
                            }
                        }
                    }
                }
                "sh" => {
                    if let Some(Object::Name(name)) = operation.operands.first() {
                        painted = true;
                        self.handle_shading_invocation(name, resources, page_index);
                    }
                }
                "BI" => {
                    painted = true;
                    bi_cursor.on_bi_operation();
                    self.stats.inline_images = self.stats.inline_images.saturating_add(1);
                    if let Some(state) = stack.last_mut() {
                        self.handle_inline_image(
                            &operation.operands,
                            &mut bi_cursor,
                            state,
                            resources,
                            page_index,
                        );
                    }
                }
                "Do" => {
                    if let Some(Object::Name(name)) = operation.operands.first() {
                        let top_snapshot = stack.last().cloned().unwrap_or_default();
                        let mut form_state = top_snapshot;
                        if self.handle_xobject_invocation(
                            name,
                            resources,
                            page_index,
                            form_depth,
                            &mut form_state,
                        )? {
                            painted = true;
                        }
                        // If Do invoked an ImageMask stencil, record fill CS on caller's state.
                        if let Some(state) = stack.last_mut() {
                            if self.is_image_mask_xobject(name, resources) {
                                self.record_paint_fill(state, resources, page_index);
                            }
                        }
                    }
                }
                _ => {}
            }
            if self.stats.globally_incomplete {
                break;
            }
        }

        if let Some(final_top) = stack.last() {
            *initial_state = final_top.clone();
        }
        Ok(painted)
    }

    fn resolve_device_or_default(
        &mut self,
        device_name: &[u8],
        resources: &ResourceContext,
        page_index: u32,
    ) -> ActiveColorSpace {
        let default_key: Option<&[u8]> = match device_name {
            b"DeviceGray" | b"G" => Some(b"DefaultGray"),
            b"DeviceRGB" | b"RGB" => Some(b"DefaultRGB"),
            b"DeviceCMYK" | b"CMYK" => Some(b"DefaultCMYK"),
            _ => None,
        };
        if let Some(default_name) = default_key {
            if let Some(resolved) =
                self.lookup_resource_color_space(default_name, resources, page_index)
            {
                return resolved;
            }
        }
        let family = normalize_color_space_name(&pdf_name(device_name));
        ActiveColorSpace::Implicit {
            is_pattern: family == "pattern",
            family,
        }
    }

    fn resolve_color_space_operand(
        &mut self,
        name: &[u8],
        resources: &ResourceContext,
        page_index: u32,
    ) -> Option<ActiveColorSpace> {
        match name {
            b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" => {
                Some(self.resolve_device_or_default(name, resources, page_index))
            }
            b"Pattern" => Some(ActiveColorSpace::Implicit {
                family: "pattern".to_string(),
                is_pattern: true,
            }),
            other => {
                let found = self.lookup_resource_color_space(other, resources, page_index);
                if found.is_none() && !self.stats.page_incomplete(page_index) {
                    self.scanner.warning(format!(
                        "Page {page_index} referenced undefined ColorSpace /{}",
                        pdf_name(other)
                    ));
                }
                found
            }
        }
    }

    fn lookup_resource_color_space(
        &mut self,
        name: &[u8],
        resources: &ResourceContext,
        page_index: u32,
    ) -> Option<ActiveColorSpace> {
        let cs_dict = self.resolve_subdict(&resources.dictionary, b"ColorSpace")?;
        let cs_object = cs_dict.get(name).ok()?;
        let path = format!("{}/ColorSpace/{}", resources.scope, pdf_name(name));
        self.resolve_color_space_object(cs_object, &path, page_index)
    }

    fn resolve_color_space_object(
        &mut self,
        object: &Object,
        scope_path: &str,
        page_index: u32,
    ) -> Option<ActiveColorSpace> {
        let mut seen = HashSet::new();
        self.resolve_color_space_object_inner(object, scope_path, page_index, 0, &mut seen)
    }

    fn resolve_color_space_object_inner(
        &mut self,
        object: &Object,
        scope_path: &str,
        page_index: u32,
        depth: usize,
        seen: &mut HashSet<ObjectId>,
    ) -> Option<ActiveColorSpace> {
        if depth > MAX_TRAVERSAL_DEPTH {
            self.scanner.truncated = true;
            self.mark_page_incomplete(
                page_index,
                format!("Page {page_index} ColorSpace resolution depth limit exceeded"),
            );
            return None;
        }
        let (resolved, obj_id) = match self.scanner.resolve_object(object) {
            Ok(value) => value,
            Err(error) => {
                self.scanner.truncated = true;
                self.mark_page_incomplete(
                    page_index,
                    format!("Page {page_index} ColorSpace reference error: {error}"),
                );
                return None;
            }
        };
        if let Some(id) = obj_id {
            if !seen.insert(id) {
                self.scanner.truncated = true;
                self.mark_page_incomplete(
                    page_index,
                    format!(
                        "Page {page_index} cyclic ColorSpace reference at {} {} R",
                        id.0, id.1
                    ),
                );
                return None;
            }
        }
        let (family, items) = color_space_family(&resolved);
        let key = obj_id
            .map(object_id_string)
            .unwrap_or_else(|| format!("{scope_path}:{family}"));
        let mut base_keys = Vec::new();
        if let Some(array) = items {
            // Indexed: [/Indexed base hival lookup]; Pattern: [/Pattern underlyingCS]
            if matches!(family.as_str(), "indexed" | "pattern") {
                if let Some(base_obj) = array.get(1) {
                    let base_path = format!("{scope_path}/base");
                    if let Some(ActiveColorSpace::Resolved {
                        key: base_key,
                        base_keys: nested,
                        ..
                    }) = self.resolve_color_space_object_inner(
                        base_obj,
                        &base_path,
                        page_index,
                        depth + 1,
                        seen,
                    ) {
                        base_keys.push(base_key);
                        base_keys.extend(nested);
                    }
                }
            }
        }
        if let Some(id) = obj_id {
            seen.remove(&id);
        }
        Some(ActiveColorSpace::Resolved {
            key,
            base_keys,
            is_pattern: family == "pattern",
        })
    }

    fn record_active_color_space(&mut self, active: &ActiveColorSpace, page_index: u32) {
        match active {
            ActiveColorSpace::DefaultGray => {
                self.record_implicit_color_space("device_gray", page_index);
            }
            ActiveColorSpace::Implicit { family, .. } => {
                self.record_implicit_color_space(family, page_index);
            }
            ActiveColorSpace::Resolved { key, base_keys, .. } => {
                self.scanner.record_color_space_usage(key, page_index);
                for base_key in base_keys {
                    self.scanner.record_color_space_usage(base_key, page_index);
                }
            }
        }
    }

    fn record_paint_fill(
        &mut self,
        state: &mut GraphicsState,
        resources: &ResourceContext,
        page_index: u32,
    ) {
        if matches!(state.fill_cs, ActiveColorSpace::DefaultGray) {
            let active = self.resolve_device_or_default(b"DeviceGray", resources, page_index);
            self.record_active_color_space(&active, page_index);
            state.fill_cs = active;
            state.fill_cs_pending = false;
        } else if state.fill_cs_pending {
            self.record_active_color_space(&state.fill_cs, page_index);
            state.fill_cs_pending = false;
        }
    }

    fn record_paint_stroke(
        &mut self,
        state: &mut GraphicsState,
        resources: &ResourceContext,
        page_index: u32,
    ) {
        if matches!(state.stroke_cs, ActiveColorSpace::DefaultGray) {
            let active = self.resolve_device_or_default(b"DeviceGray", resources, page_index);
            self.record_active_color_space(&active, page_index);
            state.stroke_cs = active;
            state.stroke_cs_pending = false;
        } else if state.stroke_cs_pending {
            self.record_active_color_space(&state.stroke_cs, page_index);
            state.stroke_cs_pending = false;
        }
    }

    fn record_implicit_color_space(&mut self, family: &str, page_index: u32) {
        let key = format!("implicit:{family}");
        if !self.scanner.color_spaces.contains_key(&key)
            && self.scanner.color_spaces.len() >= MAX_COLOR_SPACES
        {
            self.scanner.truncated = true;
            return;
        }
        let entry = self
            .scanner
            .color_spaces
            .entry(key)
            .or_insert_with(|| MutableColorSpace {
                object_id: None,
                resource_name: None,
                family: family.to_string(),
                references: 0,
                definitions: 0,
                pages: BTreeSet::new(),
                alternate: None,
                usage_count: 0,
                used_pages: BTreeSet::new(),
            });
        entry.pages.insert(page_index);
        entry.used_pages.insert(page_index);
        entry.usage_count = entry.usage_count.saturating_add(1);
    }

    fn resolve_font_operand(&self, name: &[u8], resources: &ResourceContext) -> Option<String> {
        let fonts = self.resolve_subdict(&resources.dictionary, b"Font")?;
        let font_obj = fonts.get(name).ok()?;
        let (_, font_id) = self.scanner.resolve_object(font_obj).ok()?;
        Some(font_key(font_id, &resources.scope, &pdf_name(name)))
    }

    fn handle_ext_g_state(
        &mut self,
        name: &[u8],
        resources: &ResourceContext,
        page_index: u32,
    ) -> Option<String> {
        let gs_dict = self.resolve_subdict(&resources.dictionary, b"ExtGState")?;
        let gs_obj = gs_dict.get(name).ok()?;
        let (resolved, gs_id) = self.scanner.resolve_object(gs_obj).ok()?;
        let key = ext_g_state_key(gs_id, &resources.scope, &pdf_name(name));
        self.scanner.record_transparency_usage(&key, page_index);
        // ISO 32000-1 Table 58: ExtGState /Font is `[fontRef size]`.
        let dict = resolved.as_dict().ok()?;
        let font_entry = dict.get(b"Font").ok()?;
        let (resolved_font_array, _) = self.scanner.resolve_object(font_entry).ok()?;
        let first = resolved_font_array.as_array().ok()?.first()?;
        let (_, font_id) = self.scanner.resolve_object(first).ok()?;
        font_id.map(object_id_string)
    }

    fn handle_shading_invocation(
        &mut self,
        name: &[u8],
        resources: &ResourceContext,
        page_index: u32,
    ) {
        let Some(shadings) = self.resolve_subdict(&resources.dictionary, b"Shading") else {
            return;
        };
        let Ok(shading_obj) = shadings.get(name) else {
            return;
        };
        let Ok((resolved, shading_id)) = self.scanner.resolve_object(shading_obj) else {
            return;
        };
        let dict = match resolved {
            Object::Dictionary(d) => d,
            Object::Stream(s) => s.dict,
            _ => return,
        };
        let Ok(cs_obj) = dict.get(b"ColorSpace") else {
            return;
        };
        let sh_prefix = shading_id
            .map(|id| format!("obj:{} {}", id.0, id.1))
            .unwrap_or_else(|| format!("{}/Shading/{}", resources.scope, pdf_name(name)));
        let cs_path = format!("{sh_prefix}/ColorSpace");
        if let Some(active) = self.resolve_color_space_object(cs_obj, &cs_path, page_index) {
            self.record_active_color_space(&active, page_index);
        }
    }

    fn handle_inline_image(
        &mut self,
        operands: &[Object],
        bi_cursor: &mut InlineImageCursor<'_>,
        state: &mut GraphicsState,
        resources: &ResourceContext,
        page_index: u32,
    ) {
        let fallback_dict;
        let dict = if let Some(Object::Stream(image)) = operands.first() {
            &image.dict
        } else if let Some(parsed) = bi_cursor.extract_current_dict() {
            fallback_dict = parsed;
            &fallback_dict
        } else {
            self.mark_page_incomplete(
                page_index,
                format!(
                    "Page {page_index} encountered a malformed inline image; usage marked incomplete"
                ),
            );
            return;
        };
        let is_mask = dict
            .get(b"IM")
            .or_else(|_| dict.get(b"ImageMask"))
            .ok()
            .and_then(|value| value.as_bool().ok())
            .unwrap_or(false);
        if is_mask {
            self.record_paint_fill(state, resources, page_index);
            return;
        }
        let Some(cs_obj) = dict.get(b"CS").or_else(|_| dict.get(b"ColorSpace")).ok() else {
            self.mark_page_incomplete(
                page_index,
                format!("Page {page_index} inline image is missing /CS or /ColorSpace"),
            );
            return;
        };
        self.record_inline_image_color_space(cs_obj, resources, page_index, 0);
    }

    fn record_inline_image_color_space(
        &mut self,
        cs_obj: &Object,
        resources: &ResourceContext,
        page_index: u32,
        depth: usize,
    ) {
        if depth > MAX_TRAVERSAL_DEPTH {
            self.mark_page_incomplete(
                page_index,
                format!("Page {page_index} inline image color space depth limit exceeded"),
            );
            return;
        }
        match cs_obj {
            Object::Name(name) => match name.as_slice() {
                b"G" | b"DeviceGray" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceGray", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                }
                b"RGB" | b"DeviceRGB" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceRGB", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                }
                b"CMYK" | b"DeviceCMYK" => {
                    let active =
                        self.resolve_device_or_default(b"DeviceCMYK", resources, page_index);
                    self.record_active_color_space(&active, page_index);
                }
                b"I" | b"Indexed" => {
                    self.record_implicit_color_space("indexed", page_index);
                }
                other => {
                    if let Some(active) =
                        self.lookup_resource_color_space(other, resources, page_index)
                    {
                        self.record_active_color_space(&active, page_index);
                    } else {
                        let family = normalize_color_space_name(&pdf_name(other));
                        self.record_implicit_color_space(&family, page_index);
                    }
                }
            },
            Object::Array(items) => {
                let (family, _) = color_space_family(cs_obj);
                self.record_implicit_color_space(&family, page_index);
                if family == "indexed" {
                    if let Some(base) = items.get(1) {
                        self.record_inline_image_color_space(
                            base,
                            resources,
                            page_index,
                            depth + 1,
                        );
                    }
                }
            }
            _ => {
                self.record_implicit_color_space("unknown_custom", page_index);
            }
        }
    }

    fn is_image_mask_xobject(&self, name: &[u8], resources: &ResourceContext) -> bool {
        let Some(xobjects) = self.resolve_subdict(&resources.dictionary, b"XObject") else {
            return false;
        };
        let Ok(obj) = xobjects.get(name) else {
            return false;
        };
        let Ok((Object::Stream(stream), _)) = self.scanner.resolve_object(obj) else {
            return false;
        };
        stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(object_name)
            .as_deref()
            == Some("Image")
            && stream
                .dict
                .get(b"ImageMask")
                .ok()
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(false)
    }

    fn handle_xobject_invocation(
        &mut self,
        name: &[u8],
        resources: &ResourceContext,
        page_index: u32,
        form_depth: usize,
        caller_state: &mut GraphicsState,
    ) -> Result<bool, SessionJobOperationError> {
        let Some(xobjects) = self.resolve_subdict(&resources.dictionary, b"XObject") else {
            return Ok(false);
        };
        let Ok(xobj_entry) = xobjects.get(name) else {
            return Ok(false);
        };
        let (resolved, xobj_id) = match self.scanner.resolve_object(xobj_entry) {
            Ok(value) => value,
            Err(error) => {
                self.mark_page_incomplete(
                    page_index,
                    format!(
                        "Page {page_index} XObject /{} could not be resolved: {error}",
                        pdf_name(name)
                    ),
                );
                return Ok(false);
            }
        };
        let Object::Stream(stream) = resolved else {
            return Ok(false);
        };
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(object_name)
            .unwrap_or_default();
        let xobj_name = pdf_name(name);

        if subtype == "Image" {
            let is_mask = stream
                .dict
                .get(b"ImageMask")
                .ok()
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(false);
            if !is_mask {
                if let Ok(cs_obj) = stream.dict.get(b"ColorSpace") {
                    let xobj_prefix = xobj_id
                        .map(|id| format!("obj:{} {}", id.0, id.1))
                        .unwrap_or_else(|| format!("{}/XObject/{xobj_name}", resources.scope));
                    let cs_path = format!("{xobj_prefix}/ColorSpace");
                    if let Some(active) =
                        self.resolve_color_space_object(cs_obj, &cs_path, page_index)
                    {
                        self.record_active_color_space(&active, page_index);
                    }
                }
            }
            if stream.dict.has(b"SMask") || stream.dict.has(b"Mask") {
                let key =
                    xobject_transparency_key("image_mask", xobj_id, &resources.scope, &xobj_name);
                self.scanner.record_transparency_usage(&key, page_index);
            }
            return Ok(true);
        }

        if subtype == "Form" {
            if form_depth >= self.budgets.max_form_depth {
                self.scanner.truncated = true;
                self.mark_page_incomplete(
                    page_index,
                    format!(
                        "Page {page_index} exceeded Form XObject recursion depth limit at /{xobj_name}"
                    ),
                );
                return Ok(false);
            }
            if self.page_form_invocations >= self.budgets.max_form_invocations_per_page {
                self.scanner.truncated = true;
                self.mark_page_incomplete(
                    page_index,
                    format!("Page {page_index} exceeded per-page Form XObject invocation limit"),
                );
                return Ok(false);
            }
            if self.stats.form_invocations >= self.budgets.max_total_form_invocations {
                self.mark_global_limit("Total Form XObject invocation limit exceeded");
                return Ok(false);
            }
            if let Some(id) = xobj_id {
                if !self.active_nested_streams.insert(id) {
                    self.mark_page_incomplete(
                        page_index,
                        format!(
                            "Page {page_index} Form XObject Do cycle detected at {} {} R",
                            id.0, id.1
                        ),
                    );
                    return Ok(false);
                }
            }
            self.page_form_invocations = self.page_form_invocations.saturating_add(1);
            self.stats.form_invocations = self.stats.form_invocations.saturating_add(1);

            if let Ok(group) = stream.dict.get(b"Group") {
                let is_transparency = self
                    .scanner
                    .resolve_object(group)
                    .ok()
                    .and_then(|(value, _)| {
                        value
                            .as_dict()
                            .ok()
                            .and_then(|dict| dict.get(b"S").ok())
                            .and_then(object_name)
                    })
                    .is_some_and(|group_s| group_s == "Transparency");
                if is_transparency {
                    let key = xobject_transparency_key(
                        "transparency_group",
                        xobj_id,
                        &resources.scope,
                        &xobj_name,
                    );
                    self.scanner.record_transparency_usage(&key, page_index);
                }
            }

            let form_resources = match stream.dict.get(b"Resources") {
                Ok(res_obj) => match self.scanner.resolve_object(res_obj) {
                    Ok((Object::Dictionary(dictionary), res_id)) => {
                        let fallback = xobj_id
                            .map(|id| format!("obj:{} {}", id.0, id.1))
                            .unwrap_or_else(|| format!("{}/XObject/{xobj_name}", resources.scope));
                        ResourceContext {
                            dictionary,
                            scope: resource_scope_key(res_id, &fallback),
                        }
                    }
                    _ => ResourceContext {
                        dictionary: resources.dictionary.clone(),
                        scope: resources.scope.clone(),
                    },
                },
                Err(_) => ResourceContext {
                    dictionary: resources.dictionary.clone(),
                    scope: resources.scope.clone(),
                },
            };

            let decoded = self.decode_single_stream(&stream, page_index, "Form XObject")?;
            let painted = if let Some(bytes) = decoded {
                let mut nested_state = caller_state.clone();
                self.walk_stream_bytes(
                    &bytes,
                    &form_resources,
                    page_index,
                    form_depth + 1,
                    &mut nested_state,
                )?
            } else {
                false
            };

            if let Some(id) = xobj_id {
                self.active_nested_streams.remove(&id);
            }
            return Ok(painted);
        }

        Ok(false)
    }

    fn handle_pattern_invocation(
        &mut self,
        name: &[u8],
        resources: &ResourceContext,
        page_index: u32,
        form_depth: usize,
    ) -> Result<bool, SessionJobOperationError> {
        let Some(patterns) = self.resolve_subdict(&resources.dictionary, b"Pattern") else {
            return Ok(false);
        };
        let Ok(pat_entry) = patterns.get(name) else {
            return Ok(false);
        };
        let Ok((resolved, pat_id)) = self.scanner.resolve_object(pat_entry) else {
            return Ok(false);
        };
        let pat_name = pdf_name(name);
        match resolved {
            Object::Stream(stream) => {
                // PatternType 1: Tiling pattern content stream.
                let pattern_type = stream
                    .dict
                    .get(b"PatternType")
                    .ok()
                    .and_then(|v| v.as_i64().ok())
                    .unwrap_or(1);
                if pattern_type != 1 {
                    return Ok(false);
                }
                if form_depth >= self.budgets.max_form_depth {
                    self.scanner.truncated = true;
                    self.mark_page_incomplete(
                        page_index,
                        format!(
                            "Page {page_index} exceeded Pattern recursion depth limit at /{pat_name}"
                        ),
                    );
                    return Ok(false);
                }
                if self.page_form_invocations >= self.budgets.max_form_invocations_per_page {
                    self.scanner.truncated = true;
                    self.mark_page_incomplete(
                        page_index,
                        format!(
                            "Page {page_index} exceeded per-page Form/Pattern invocation limit"
                        ),
                    );
                    return Ok(false);
                }
                if self.stats.form_invocations >= self.budgets.max_total_form_invocations {
                    self.mark_global_limit("Total Form/Pattern invocation limit exceeded");
                    return Ok(false);
                }
                if let Some(id) = pat_id {
                    if !self.active_nested_streams.insert(id) {
                        self.mark_page_incomplete(
                            page_index,
                            format!(
                                "Page {page_index} Pattern stream cycle detected at {} {} R",
                                id.0, id.1
                            ),
                        );
                        return Ok(false);
                    }
                }
                self.page_form_invocations = self.page_form_invocations.saturating_add(1);
                self.stats.form_invocations = self.stats.form_invocations.saturating_add(1);

                let pat_resources = match stream.dict.get(b"Resources") {
                    Ok(res_obj) => match self.scanner.resolve_object(res_obj) {
                        Ok((Object::Dictionary(dictionary), res_id)) => {
                            let fallback = pat_id
                                .map(|id| format!("obj:{} {}", id.0, id.1))
                                .unwrap_or_else(|| {
                                    format!("{}/Pattern/{pat_name}", resources.scope)
                                });
                            ResourceContext {
                                dictionary,
                                scope: resource_scope_key(res_id, &fallback),
                            }
                        }
                        _ => ResourceContext {
                            dictionary: resources.dictionary.clone(),
                            scope: resources.scope.clone(),
                        },
                    },
                    Err(_) => ResourceContext {
                        dictionary: resources.dictionary.clone(),
                        scope: resources.scope.clone(),
                    },
                };
                let decoded = self.decode_single_stream(&stream, page_index, "Pattern")?;
                let painted = if let Some(bytes) = decoded {
                    let mut nested_state = GraphicsState::default();
                    self.walk_stream_bytes(
                        &bytes,
                        &pat_resources,
                        page_index,
                        form_depth + 1,
                        &mut nested_state,
                    )?
                } else {
                    false
                };
                if let Some(id) = pat_id {
                    self.active_nested_streams.remove(&id);
                }
                Ok(painted)
            }
            Object::Dictionary(dict) => {
                // PatternType 2: Shading pattern.
                if let Ok(shading_obj) = dict.get(b"Shading") {
                    if let Ok((resolved_shading, sh_id)) = self.scanner.resolve_object(shading_obj)
                    {
                        let sh_dict = match resolved_shading {
                            Object::Dictionary(d) => d,
                            Object::Stream(s) => s.dict,
                            _ => return Ok(false),
                        };
                        if let Ok(cs_obj) = sh_dict.get(b"ColorSpace") {
                            let sh_prefix = sh_id
                                .map(|id| format!("obj:{} {}", id.0, id.1))
                                .unwrap_or_else(|| {
                                    format!("{}/Pattern/{pat_name}/Shading", resources.scope)
                                });
                            let cs_path = format!("{sh_prefix}/ColorSpace");
                            if let Some(active) =
                                self.resolve_color_space_object(cs_obj, &cs_path, page_index)
                            {
                                self.record_active_color_space(&active, page_index);
                                return Ok(true);
                            }
                        }
                    }
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn resolve_subdict(&self, parent: &Dictionary, key: &[u8]) -> Option<Dictionary> {
        let obj = parent.get(key).ok()?;
        match self.scanner.resolve_object(obj).ok()? {
            (Object::Dictionary(dict), _) => Some(dict),
            _ => None,
        }
    }
}

fn is_pattern_cs(active: &ActiveColorSpace) -> bool {
    match active {
        ActiveColorSpace::DefaultGray => false,
        ActiveColorSpace::Implicit { is_pattern, .. }
        | ActiveColorSpace::Resolved { is_pattern, .. } => *is_pattern,
    }
}

fn text_operator_has_payload(operator: &str, operands: &[Object]) -> bool {
    match operator {
        "Tj" | "'" => operands
            .first()
            .is_some_and(|obj| matches!(obj, Object::String(bytes, _) if !bytes.is_empty())),
        "\"" => operands
            .get(2)
            .is_some_and(|obj| matches!(obj, Object::String(bytes, _) if !bytes.is_empty())),
        "TJ" => operands.first().is_some_and(|obj| {
            let Object::Array(items) = obj else {
                return false;
            };
            items
                .iter()
                .any(|item| matches!(item, Object::String(bytes, _) if !bytes.is_empty()))
        }),
        _ => false,
    }
}

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0')
}

fn is_pdf_boundary(byte: u8) -> bool {
    is_pdf_whitespace(byte)
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn skip_pdf_literal_string(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = i.saturating_add(2),
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

fn matches_keyword_at(bytes: &[u8], pos: usize, kw: &[u8]) -> bool {
    if !bytes.get(pos..pos + kw.len()).is_some_and(|s| s == kw) {
        return false;
    }
    let before_ok = pos == 0 || is_pdf_boundary(bytes[pos - 1]);
    let after_ok = bytes
        .get(pos + kw.len())
        .is_none_or(|b| is_pdf_whitespace(*b));
    before_ok && after_ok
}

/// Monotonic single-pass cursor over raw content-stream bytes for locating `BI ... ID ... EI`
/// inline image dictionaries when `lopdf`'s decoder skipped them (e.g., filtered inline images
/// or custom `/CS` resource names). Guarantees at most $O(\text{bytes.len()})$ total scan work
/// across all `BI` operators in the stream.
struct InlineImageCursor<'s> {
    bytes: &'s [u8],
    offset: usize,
    scanned_bi: usize,
    op_index: usize,
}

impl<'s> InlineImageCursor<'s> {
    fn new(bytes: &'s [u8]) -> Self {
        Self {
            bytes,
            offset: 0,
            scanned_bi: 0,
            op_index: 0,
        }
    }

    fn on_bi_operation(&mut self) {
        self.op_index = self.op_index.saturating_add(1);
    }

    fn extract_current_dict(&mut self) -> Option<Dictionary> {
        let target_index = self.op_index.checked_sub(1)?;
        let bytes = self.bytes;
        let mut i = self.offset;
        while i < bytes.len() {
            match bytes[i] {
                b'%' => {
                    while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                        i += 1;
                    }
                }
                b'(' => i = skip_pdf_literal_string(bytes, i),
                b'<' if bytes.get(i + 1) == Some(&b'<') => i += 2,
                b'<' => {
                    i += 1;
                    while i < bytes.len() && bytes[i] != b'>' {
                        i += 1;
                    }
                    i = i.saturating_add(1).min(bytes.len());
                }
                _ if matches_keyword_at(bytes, i, b"BI") => {
                    let header_start = i + 2;
                    let header_limit = header_start
                        .saturating_add(MAX_INLINE_IMAGE_HEADER_BYTES)
                        .min(bytes.len());
                    let mut j = header_start;
                    let mut id_pos = None;
                    while j < header_limit {
                        match bytes[j] {
                            b'%' => {
                                while j < header_limit && !matches!(bytes[j], b'\r' | b'\n') {
                                    j += 1;
                                }
                            }
                            b'(' => j = skip_pdf_literal_string(bytes, j).min(header_limit),
                            _ if matches_keyword_at(bytes, j, b"ID") => {
                                id_pos = Some(j);
                                break;
                            }
                            _ => j += 1,
                        }
                    }
                    let Some(id_pos) = id_pos else {
                        self.offset = bytes.len();
                        return None;
                    };
                    // Advance past the corresponding EI marker so the cursor stays monotonic.
                    let mut k = id_pos + 2;
                    let mut next_offset = None;
                    while k + 2 < bytes.len() {
                        if is_pdf_whitespace(bytes[k])
                            && bytes[k + 1] == b'E'
                            && bytes[k + 2] == b'I'
                            && bytes.get(k + 3).is_none_or(|b| is_pdf_whitespace(*b))
                        {
                            next_offset = Some(k + 3);
                            break;
                        }
                        k += 1;
                    }
                    let current = self.scanned_bi;
                    self.scanned_bi = self.scanned_bi.saturating_add(1);
                    self.offset = next_offset.unwrap_or(bytes.len());
                    if current == target_index {
                        let header = &bytes[header_start..id_pos];
                        let mut wrapped = Vec::with_capacity(header.len() + 14);
                        wrapped.extend_from_slice(b"<< ");
                        wrapped.extend_from_slice(header);
                        wrapped.extend_from_slice(b" >> BIDICT");
                        let parsed = Content::decode_strict(&wrapped).ok()?;
                        if parsed.operations.len() != 1 {
                            return None;
                        }
                        let [Object::Dictionary(dict)] = parsed.operations[0].operands.as_slice()
                        else {
                            return None;
                        };
                        return Some(dict.clone());
                    }
                    i = self.offset;
                }
                _ => i += 1,
            }
        }
        self.offset = bytes.len();
        None
    }
}
