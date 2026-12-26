use super::walk::{dict_of, int, name};
use super::*;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(relative)
}

fn image_settings(downsample: bool, compression: ImageCompression) -> ImageSettings {
    ImageSettings {
        downsample,
        target_ppi: 150.0,
        above_ppi: 225.0,
        compression,
    }
}

fn settings() -> OptimizeSettings {
    let images = image_settings(true, ImageCompression::Jpeg { quality: 60 });
    OptimizeSettings {
        color: images,
        gray: images,
        remove_unused_xobjects: true,
        discard_thumbnails: true,
        discard_alternate_images: true,
        flate_unencoded: true,
        object_streams: true,
    }
}

/// Deterministic noise: incompressible for Flate, so a resampled JPEG is clearly smaller.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as u8
        })
        .collect()
}

fn rgb_image(w: i64, h: i64, seed: u32) -> Stream {
    let samples = noise((w * h * 3) as usize, seed);
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w,
            "Height" => h,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&samples, 6),
    )
}

/// A one-page document whose page draws each `(name, image, side)` as a `side`-point square,
/// with `extra` names listed in the resources but not drawn.
struct Builder {
    document: Document,
    pages_id: ObjectId,
    xobjects: Dictionary,
    content: String,
}

impl Builder {
    fn new() -> Self {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        Builder {
            document,
            pages_id,
            xobjects: Dictionary::new(),
            content: String::new(),
        }
    }

    fn add(&mut self, object: impl Into<Object>) -> ObjectId {
        self.document.add_object(object)
    }

    fn draw(&mut self, key: &str, id: ObjectId, side: f64) {
        self.xobjects.set(key, id);
        self.content
            .push_str(&format!("q {side} 0 0 {side} 10 10 cm /{key} Do Q\n"));
    }

    fn list(&mut self, key: &str, id: ObjectId) {
        self.xobjects.set(key, id);
    }

    fn finish(mut self, page_extra: Dictionary) -> (Document, ObjectId) {
        let content = std::mem::take(&mut self.content).into_bytes();
        let content = self.add(Stream::new(Dictionary::new(), content));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => self.pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Resources" => dictionary! { "XObject" => self.xobjects },
        };
        page.extend(&page_extra);
        let page_id = self.document.add_object(page);
        self.document.objects.insert(
            self.pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog = self.document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => self.pages_id,
        });
        self.document.trailer.set("Root", catalog);
        (self.document, page_id)
    }
}

fn size(document: &Document, id: ObjectId) -> (i64, i64, Vec<u8>) {
    let reference = Object::Reference(id);
    let dict = dict_of(document, &reference).unwrap();
    (
        int(dict, b"Width").unwrap(),
        int(dict, b"Height").unwrap(),
        name(dict, b"Filter").unwrap_or_default().to_vec(),
    )
}

fn page_xobjects(document: &Document, page: ObjectId) -> Vec<Vec<u8>> {
    let page = document.get_dictionary(page).unwrap();
    let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
    let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
    xobjects.iter().map(|(key, _)| key.clone()).collect()
}

#[test]
fn effective_resolution_follows_the_matrices_and_forms() {
    let mut builder = Builder::new();
    let image = builder.add(rgb_image(600, 300, 1));
    // 600 px over 288 pt = 150 ppi across, 300 px over 288 pt = 75 ppi down: 75.
    builder.draw("Im1", image, 288.0);
    // The form doubles the scale: its use is at 37.5 ppi, the smaller one.
    let form = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Matrix" => vec![2.into(), 0.into(), 0.into(), 2.into(), 0.into(), 0.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im" => image } },
        },
        b"/Im Do".to_vec(),
    ));
    builder.draw("Fm1", form, 288.0);
    let (document, page) = builder.finish(Dictionary::new());
    let resolutions = walk::effective_resolutions(&document, &[page]);
    let ppi = resolutions.ppi[&image];
    assert!((ppi - 37.5).abs() < 1e-6, "{ppi}");
}

fn run_optimize(document: &mut Document, settings: &OptimizeSettings) -> OptimizeReport {
    let pdfium = crate::pdf_engine::get_pdfium().unwrap();
    optimize(pdfium.bindings(), document, settings).0
}

#[test]
fn unreadable_content_keeps_every_image_at_its_resolution() {
    let mut builder = Builder::new();
    let image = builder.add(rgb_image(1200, 1200, 2));
    builder.draw("Im1", image, 288.0);
    builder
        .content
        .push_str("q 1 0 0 1 0 0 cm /Im1 Do Q (unterminated");
    // The stream can't be read to its end, so the image's largest use is unknown.
    let (mut document, page) = builder.finish(Dictionary::new());
    let resolutions = walk::effective_resolutions(&document, &[page]);
    assert!(resolutions
        .ppi
        .get(&image)
        .is_none_or(|ppi| ppi.is_infinite()));
    run_optimize(&mut document, &settings());
    assert_eq!(size(&document, image).0, 1200);
}

#[test]
fn images_above_the_threshold_are_resampled_to_the_target() {
    let mut builder = Builder::new();
    // 1200 px over 288 pt (4 in): 300 ppi, above 225 → 150 ppi = 600 px.
    let large = builder.add(rgb_image(1200, 1200, 3));
    builder.draw("Im1", large, 288.0);
    // 100 px over 288 pt: 25 ppi, below the threshold; small enough to stay as it is.
    let small = builder.add(rgb_image(40, 40, 4));
    builder.draw("Im2", small, 288.0);
    let (mut document, _) = builder.finish(Dictionary::new());
    let report = run_optimize(&mut document, &settings());
    assert_eq!(size(&document, large), (600, 600, b"DCTDecode".to_vec()));
    assert_eq!(size(&document, small), (40, 40, b"FlateDecode".to_vec()));
    assert_eq!(report.images, 2);
    assert_eq!(report.images_resampled, 1);
    assert!(report.image_bytes_after < report.image_bytes_before);
    // The JPEG decodes at its new size.
    let Object::Stream(stream) = &document.objects[&large] else {
        panic!()
    };
    let decoded = image::load_from_memory(&stream.content).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (600, 600));
}

#[test]
fn flate_keeps_resampled_images_lossless() {
    let mut builder = Builder::new();
    let large = builder.add(rgb_image(1200, 1200, 5));
    builder.draw("Im1", large, 288.0);
    let (mut document, _) = builder.finish(Dictionary::new());
    let mut settings = settings();
    settings.color = image_settings(true, ImageCompression::Flate);
    run_optimize(&mut document, &settings);
    assert_eq!(size(&document, large), (600, 600, b"FlateDecode".to_vec()));
}

#[test]
fn an_image_drawn_beyond_the_pages_is_not_resampled() {
    let mut builder = Builder::new();
    let large = builder.add(rgb_image(1200, 1200, 6));
    builder.draw("Im1", large, 288.0);
    // An annotation appearance draws the same image too, where the walk doesn't look.
    let appearance = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 600.into(), 600.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im" => large } },
        },
        b"q 600 0 0 600 0 0 cm /Im Do Q".to_vec(),
    ));
    let annotation = builder.add(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![0.into(), 0.into(), 600.into(), 600.into()],
        "AP" => dictionary! { "N" => appearance },
    });
    let (mut document, _) = builder.finish(dictionary! { "Annots" => vec![annotation.into()] });
    let report = run_optimize(&mut document, &settings());
    // Recompressed at its own size, never resampled.
    assert_eq!(size(&document, large), (1200, 1200, b"DCTDecode".to_vec()));
    assert_eq!(report.images_resampled, 0);
    assert_eq!(report.images_recompressed, 1);
}

#[test]
fn a_soft_mask_is_resampled_with_its_image() {
    let mut builder = Builder::new();
    let mask = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1200,
            "Height" => 1200,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        noise(1200 * 1200, 7),
    ));
    let mut image = rgb_image(1200, 1200, 8);
    image.dict.set("SMask", mask);
    let image = builder.add(image);
    builder.draw("Im1", image, 288.0);
    let (mut document, _) = builder.finish(Dictionary::new());
    run_optimize(&mut document, &settings());
    assert_eq!(size(&document, image), (600, 600, b"DCTDecode".to_vec()));
    assert_eq!(size(&document, mask), (600, 600, b"FlateDecode".to_vec()));
}

#[test]
fn a_shared_soft_mask_keeps_its_images_at_their_size() {
    let mut builder = Builder::new();
    let mask = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1200,
            "Height" => 1200,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        noise(1200 * 1200, 9),
    ));
    let mut first = rgb_image(1200, 1200, 10);
    first.dict.set("SMask", mask);
    let first = builder.add(first);
    let mut second = rgb_image(1200, 1200, 11);
    second.dict.set("SMask", mask);
    let second = builder.add(second);
    builder.draw("Im1", first, 288.0);
    builder.draw("Im2", second, 288.0);
    let (mut document, _) = builder.finish(Dictionary::new());
    run_optimize(&mut document, &settings());
    assert_eq!(size(&document, first).0, 1200);
    assert_eq!(size(&document, mask).0, 1200);
}

#[test]
fn colour_spaces_and_masks_it_cannot_read_are_left_alone() {
    let mut builder = Builder::new();
    // Truncated CMYK (only 3-channel byte count instead of 4-channel) MUST fail closed.
    let mut truncated_cmyk = rgb_image(1200, 1200, 12);
    truncated_cmyk.dict.set("ColorSpace", "DeviceCMYK");
    let truncated_cmyk = builder.add(truncated_cmyk);

    // Explicit /Mask must stay untouched.
    let mut with_mask = rgb_image(1200, 1200, 13);
    with_mask.dict.set(
        "Mask",
        vec![
            0.into(),
            10.into(),
            0.into(),
            10.into(),
            0.into(),
            10.into(),
        ],
    );
    let with_mask = builder.add(with_mask);

    // Stencil /ImageMask true must stay untouched.
    let mut image_mask = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1200,
            "Height" => 1200,
            "ImageMask" => true,
            "BitsPerComponent" => 1,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&noise(150 * 1200, 14), 6),
    );
    image_mask.dict.set("Decode", vec![0.into(), 1.into()]);
    let image_mask = builder.add(image_mask);

    // Dangling DecodeParms reference (9999 0 R) must fail closed.
    let mut dangling_parms = rgb_image(1200, 1200, 15);
    dangling_parms
        .dict
        .set("DecodeParms", Object::Reference((9999, 0)));
    let dangling_parms = builder.add(dangling_parms);

    // Unresolved named resource ColorSpace (/CS1) must fail closed.
    let mut named_cs = rgb_image(1200, 1200, 16);
    named_cs.dict.set("ColorSpace", "CS1");
    let named_cs = builder.add(named_cs);

    // Valid indirect DecodeParms (<< /Predictor 1 >>) IS now optimized.
    let mut by_reference = rgb_image(1200, 1200, 17);
    let parms = builder.add(dictionary! { "Predictor" => 1 });
    by_reference.dict.set("DecodeParms", parms);
    let by_reference = builder.add(by_reference);

    // Valid 4-channel CMYK IS now optimized.
    let cmyk_samples = noise(1200 * 1200 * 4, 18);
    let valid_cmyk = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1200,
            "Height" => 1200,
            "ColorSpace" => "DeviceCMYK",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&cmyk_samples, 6),
    ));

    builder.draw("Im1", truncated_cmyk, 288.0);
    builder.draw("Im2", with_mask, 288.0);
    builder.draw("Im3", image_mask, 288.0);
    builder.draw("Im4", dangling_parms, 288.0);
    builder.draw("Im5", named_cs, 288.0);
    builder.draw("Im6", by_reference, 288.0);
    builder.draw("Im7", valid_cmyk, 288.0);
    let (mut document, _) = builder.finish(Dictionary::new());
    let report = run_optimize(&mut document, &settings());
    for id in [
        truncated_cmyk,
        with_mask,
        image_mask,
        dangling_parms,
        named_cs,
    ] {
        assert_eq!(size(&document, id), (1200, 1200, b"FlateDecode".to_vec()));
    }
    assert_eq!(
        size(&document, by_reference),
        (600, 600, b"DCTDecode".to_vec())
    );
    assert_eq!(
        size(&document, valid_cmyk),
        (600, 600, b"DCTDecode".to_vec())
    );
    assert_eq!(report.images_resampled, 2);
}

#[test]
fn ycbcr_jpegs_are_read_and_others_left_alone() {
    let samples = noise(64 * 64 * 3, 15);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode(&samples, 64, 64, image::ExtendedColorType::Rgb8)
        .unwrap();
    let header = images::jpeg_header(&jpeg).unwrap();
    let stream = |parms: Option<Dictionary>| {
        let mut dict = dictionary! { "Filter" => "DCTDecode" };
        if let Some(parms) = parms {
            dict.set("DecodeParms", parms);
        }
        Stream::new(dict, jpeg.clone())
    };
    assert!(images::jpeg_reads_alike(&stream(None), 3, &header));
    assert!(images::jpeg_reads_alike(
        &stream(Some(dictionary! { "ColorTransform" => 1 })),
        3,
        &header
    ));
    // Stored RGB per the filter, while the decoder would convert from YCbCr.
    assert!(!images::jpeg_reads_alike(
        &stream(Some(dictionary! { "ColorTransform" => 0 })),
        3,
        &header
    ));
    // The wrong number of components.
    assert!(!images::jpeg_reads_alike(&stream(None), 1, &header));
}

fn gray_jpeg_in_flate(w: u32, h: u32, seed: u32, parms: Option<Object>) -> Stream {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
        .encode(
            &noise((w * h) as usize, seed),
            w,
            h,
            image::ExtendedColorType::L8,
        )
        .unwrap();
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(w),
        "Height" => i64::from(h),
        "ColorSpace" => "DeviceGray",
        "BitsPerComponent" => 8,
        "Filter" => vec![Object::from("FlateDecode"), Object::from("DCTDecode")],
    };
    if let Some(parms) = parms {
        dict.set("DecodeParms", parms);
    }
    Stream::new(dict, miniz_oxide::deflate::compress_to_vec_zlib(&jpeg, 6))
}

#[test]
fn a_jpeg_inside_flate_is_read_through_the_flate_layer() {
    let mut builder = Builder::new();
    // Scanners write `[/FlateDecode /DCTDecode]`; 1200 px over 288 pt is 300 ppi.
    let wrapped = builder.add(gray_jpeg_in_flate(1200, 1200, 30, None));
    builder.draw("Im1", wrapped, 288.0);
    // A single parameter dictionary for two filters is ambiguous: left alone.
    let ambiguous = builder.add(gray_jpeg_in_flate(
        1200,
        1200,
        31,
        Some(Object::Dictionary(dictionary! { "Predictor" => 1 })),
    ));
    builder.draw("Im2", ambiguous, 288.0);
    let (mut document, _) = builder.finish(Dictionary::new());
    let report = run_optimize(&mut document, &settings());
    assert_eq!(size(&document, wrapped), (600, 600, b"DCTDecode".to_vec()));
    assert_eq!(size(&document, ambiguous).0, 1200);
    assert_eq!(report.images_resampled, 1);
}

#[test]
fn listed_but_undrawn_xobjects_are_removed() {
    let mut builder = Builder::new();
    let drawn = builder.add(rgb_image(20, 20, 16));
    let unused = builder.add(rgb_image(20, 20, 17));
    builder.draw("Im1", drawn, 72.0);
    builder.list("Im2", unused);
    let (mut document, page) = builder.finish(Dictionary::new());
    let report = run_optimize(&mut document, &settings());
    assert_eq!(report.unused_xobjects, 1);
    assert_eq!(page_xobjects(&document, page), vec![b"Im1".to_vec()]);
    // The rewrite then drops the image itself.
    document.prune_objects();
    assert!(!document.objects.contains_key(&unused));
}

#[test]
fn a_name_written_in_any_stream_keeps_its_xobject() {
    let mut builder = Builder::new();
    let drawn = builder.add(rgb_image(20, 20, 18));
    let unused = builder.add(rgb_image(20, 20, 19));
    builder.draw("Im1", drawn, 72.0);
    builder.list("Im2", unused);
    // A form somewhere else writes the name: it might draw it through these resources.
    let other = builder.add(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()] },
        b"/Im2 Do".to_vec(),
    ));
    let annotation = builder.add(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![0.into(), 0.into(), 1.into(), 1.into()],
        "AP" => dictionary! { "N" => other },
    });
    let (mut document, page) = builder.finish(dictionary! { "Annots" => vec![annotation.into()] });
    let report = run_optimize(&mut document, &settings());
    assert_eq!(report.unused_xobjects, 0);
    assert_eq!(page_xobjects(&document, page).len(), 2);
}

#[test]
fn shared_resources_are_not_cleaned() {
    let mut builder = Builder::new();
    let drawn = builder.add(rgb_image(20, 20, 20));
    let unused = builder.add(rgb_image(20, 20, 21));
    builder.draw("Im1", drawn, 72.0);
    builder.list("Im2", unused);
    let (mut document, page) = builder.finish(Dictionary::new());
    // Move the XObject dictionary into an object a form shares with the page.
    let xobjects = document
        .get_dictionary(page)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"XObject")
        .unwrap()
        .clone();
    let shared = document.add_object(xobjects);
    let form = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Resources" => dictionary! { "XObject" => shared },
        },
        Vec::new(),
    ));
    let Object::Dictionary(page_dict) = document.objects.get_mut(&page).unwrap() else {
        panic!()
    };
    page_dict.set(
        "Resources",
        dictionary! { "XObject" => shared, "Hidden" => form },
    );
    let report = run_optimize(&mut document, &settings());
    assert_eq!(report.unused_xobjects, 0);
}

#[test]
fn thumbnails_alternates_and_unencoded_streams_are_cleaned() {
    let mut builder = Builder::new();
    let thumbnail = builder.add(rgb_image(10, 10, 22));
    let alternate = builder.add(rgb_image(10, 10, 23));
    let mut image = rgb_image(20, 20, 24);
    image.dict.set(
        "Alternates",
        vec![Object::Dictionary(dictionary! { "Image" => alternate })],
    );
    let image = builder.add(image);
    builder.draw("Im1", image, 72.0);
    let metadata = builder.add(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<x:xmpmeta xmlns:x='adobe:ns:meta/'>".repeat(20),
    ));
    let (mut document, page) = builder.finish(dictionary! { "Thumb" => thumbnail });
    let catalog = document
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    if let Object::Dictionary(dict) = document.objects.get_mut(&catalog).unwrap() {
        dict.set("Metadata", metadata);
    }
    // The page content ("q 72 0 0 72 10 10 cm /Im1 Do Q") is stored without a filter.
    builder_content_long_enough(&mut document, page);
    let report = run_optimize(&mut document, &settings());
    assert_eq!(report.thumbnails, 1);
    assert_eq!(report.alternate_images, 1);
    assert!(report.streams_compressed >= 1);
    assert!(!document.get_dictionary(page).unwrap().has(b"Thumb"));
    let Object::Stream(metadata) = &document.objects[&metadata] else {
        panic!()
    };
    assert!(!metadata.dict.has(b"Filter"));
}

/// Pads the page content so compressing it pays.
fn builder_content_long_enough(document: &mut Document, page: ObjectId) {
    let contents = document.get_page_contents(page)[0];
    if let Object::Stream(stream) = document.objects.get_mut(&contents).unwrap() {
        let mut content = stream.content.clone();
        content.extend(b"q Q\n".repeat(64));
        stream.set_content(content);
    }
}

#[test]
fn settings_out_of_range_are_refused() {
    let mut bad = settings();
    bad.color.target_ppi = 5.0;
    assert!(validate_request(&bad).is_err());
    let mut bad = settings();
    bad.gray.above_ppi = 100.0;
    assert!(validate_request(&bad).is_err());
    let mut bad = settings();
    bad.color.compression = ImageCompression::Jpeg { quality: 0 };
    assert!(validate_request(&bad).is_err());
    assert!(validate_request(&settings()).is_ok());
}

#[test]
fn settings_wire_format_is_camel_case_with_tagged_compression() {
    let json = serde_json::json!({
        "color": { "downsample": true, "targetPpi": 150.0, "abovePpi": 225.0, "compression": { "kind": "jpeg", "quality": 60 } },
        "gray": { "downsample": false, "targetPpi": 150.0, "abovePpi": 225.0, "compression": { "kind": "flate" } },
        "removeUnusedXobjects": true,
        "discardThumbnails": true,
        "discardAlternateImages": false,
        "flateUnencoded": true,
        "objectStreams": true,
    });
    let parsed: OptimizeSettings = serde_json::from_value(json).unwrap();
    assert_eq!(
        parsed.color.compression,
        ImageCompression::Jpeg { quality: 60 }
    );
    assert_eq!(parsed.gray.compression, ImageCompression::Flate);
    let unknown = serde_json::json!({ "color": {}, "extra": 1 });
    assert!(serde_json::from_value::<OptimizeSettings>(unknown).is_err());
}

fn write_document(document: &mut Document, dir: &Path) -> PathBuf {
    let path = dir.join("input.pdf");
    document.save(&path).unwrap();
    path
}

#[test]
fn an_optimized_copy_is_smaller_and_keeps_its_pages() {
    let pdfium = crate::pdf_engine::get_pdfium().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut builder = Builder::new();
    let large = builder.add(rgb_image(1200, 1200, 25));
    builder.draw("Im1", large, 288.0);
    let unused = builder.add(rgb_image(300, 300, 26));
    builder.list("Im2", unused);
    let (mut document, _) = builder.finish(Dictionary::new());
    let input = write_document(&mut document, dir.path());
    let output = dir.path().join("optimized.pdf");
    let report =
        write_optimized_copy(pdfium.bindings(), &input, None, &settings(), &output).unwrap();
    assert_eq!(report.images_resampled, 1);
    assert_eq!(report.unused_xobjects, 1);
    assert!(!report.signatures_invalidated);
    assert!(report.output_bytes * 4 < report.input_bytes, "{report:?}");
    assert_eq!(report.input_bytes, std::fs::metadata(&input).unwrap().len());
    // No temporary plain copy is left beside the output.
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    // The copy is a PDF 1.5+ file with object streams.
    let bytes = std::fs::read(&output).unwrap();
    assert!(bytes.windows(b"/ObjStm".len()).any(|w| w == b"/ObjStm"));
}

#[test]
fn fixtures_survive_optimization_with_the_same_pages() {
    let pdfium = crate::pdf_engine::get_pdfium().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "pdf/minimal.pdf",
        "pdf/annotations.pdf",
        "pdf/reorder-rich.pdf",
        "pdf/reorder-with-form.pdf",
        "pdf/three-distinct-pages.pdf",
        "pdf/ai-text-rich.pdf",
    ] {
        let output = dir.path().join("out.pdf");
        write_optimized_copy(
            pdfium.bindings(),
            &fixture(name),
            None,
            &settings(),
            &output,
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[test]
fn password_protected_documents_are_refused() {
    let pdfium = crate::pdf_engine::get_pdfium().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out.pdf");
    let error = write_optimized_copy(
        pdfium.bindings(),
        &fixture("pdf/encrypted.pdf"),
        Some("fixture-password"),
        &settings(),
        &output,
    )
    .unwrap_err();
    assert!(error.contains("Parola korumalı"), "{error}");
    assert!(!output.exists());
}

/// CAP-01 (Prompt 11 G2): the optimizer reports signature loss from the canonical discovery.
#[test]
fn optimized_copies_report_signature_loss_from_the_canonical_discovery() {
    let pdfium = crate::pdf_engine::get_pdfium().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("signature");
    for (name, invalidated) in [
        ("sig-09-rsa-pkcs1-sha256.pdf", true),
        ("sig-signed-kid-field.pdf", true),
        ("sig-03-empty-signature-field.pdf", false),
        ("sig-01-unsigned.pdf", false),
    ] {
        let output = dir.path().join(format!("optimized-{name}"));
        let report = write_optimized_copy(
            pdfium.bindings(),
            &fixtures.join(name),
            None,
            &settings(),
            &output,
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(report.signatures_invalidated, invalidated, "{name}");
    }
}

// ============================================================================
// Madde 22: LZW, Indirect Filter/DecodeParms, CCITT G4, JPX, JBIG2, CMYK/Lab/
// Indexed, /ColorTransform 0 & RGB JPEG, /Default* CS, and Strip Merging tests
// ============================================================================

/// Renders page 0 of `doc` to RGB via PDFium and returns `(rgb, w, h)`.
fn render_doc_page0(doc: &mut Document) -> (Vec<u8>, i32, i32) {
    let pdfium = crate::pdf_engine::get_pdfium().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = write_document(doc, dir.path());
    let raw = RawDocument::open(pdfium.bindings(), path.to_str().unwrap(), None).unwrap();
    let page = RawPage::load(&raw, 0).unwrap();
    render_page_rgb(pdfium.bindings(), page.handle).unwrap()
}

/// Computes normalized RGB Mean Absolute Error in `[0.0, 1.0]`.
fn rgb_mae(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    (sum as f64) / (a.len() as f64 * 255.0)
}

/// Encodes `rows` with PNG Up predictor (tag 2) for `row_bytes`-wide rows.
fn apply_png_up_predictor(raw: &[u8], row_bytes: usize) -> Vec<u8> {
    assert_eq!(raw.len() % row_bytes, 0);
    let mut out = Vec::with_capacity(raw.len() + raw.len() / row_bytes);
    let mut prev = vec![0u8; row_bytes];
    for row in raw.chunks_exact(row_bytes) {
        out.push(2); // PNG Up filter tag
        for (i, &b) in row.iter().enumerate() {
            out.push(b.wrapping_sub(prev[i]));
        }
        prev.copy_from_slice(row);
    }
    out
}

/// Encodes `rows` with TIFF Predictor 2 (horizontal differencing, 8-bit `colors` channels).
fn apply_tiff_predictor_2(raw: &[u8], columns: usize, colors: usize) -> Vec<u8> {
    let row_bytes = columns * colors;
    assert_eq!(raw.len() % row_bytes, 0);
    let mut out = raw.to_vec();
    for row in out.chunks_exact_mut(row_bytes) {
        for i in (colors..row_bytes).rev() {
            row[i] = row[i].wrapping_sub(row[i - colors]);
        }
    }
    out
}

#[test]
fn lzw_early_change_1_and_0_transitions_clear_kwkwk_freeze() {
    // 1. Deterministic KwKwK triggers (`ABABAB...` and `AAAA...`).
    let mut kwkwk_input = Vec::new();
    for _ in 0..400 {
        kwkwk_input.extend_from_slice(b"ABABABABABACDC");
    }
    kwkwk_input.extend(std::iter::repeat_n(b'Z', 500));

    // 2. Large pseudo-random + repetitive payload that crosses 9->10->11->12 bits AND
    //    hits 4096 table capacity (tested with both CLEAR reset and frozen table).
    let mut big = Vec::with_capacity(30_000);
    let mut state = 0x1234_5678u32;
    for i in 0..30_000u32 {
        if i % 17 < 4 {
            big.push((i % 7) as u8);
        } else {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            big.push((state >> 24) as u8);
        }
    }

    for &early_change in &[true, false] {
        for &emit_clear in &[true, false] {
            for payload in [&[][..], &kwkwk_input[..], &big[..]] {
                let encoded = lzw::encode_pdf_lzw(payload, early_change, emit_clear);
                let decoded = lzw::decompress_pdf_lzw(&encoded, early_change, 1 << 20).unwrap();
                assert_eq!(
                    decoded,
                    payload,
                    "early_change={early_change} emit_clear={emit_clear} len={}",
                    payload.len()
                );
            }
        }
    }

    // Cross-verify our LZW streams (both EarlyChange=1 and EarlyChange=0) directly through PDFium!
    let w = 128u32;
    let h = 128u32;
    let raw_rgb = noise((w * h * 3) as usize, 99);
    for &early_change in &[true, false] {
        let lzw_bytes = lzw::encode_pdf_lzw(&raw_rgb, early_change, false);
        let mut builder = Builder::new();
        let img = builder.add(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(w),
                "Height" => i64::from(h),
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "LZWDecode",
                "DecodeParms" => dictionary! { "EarlyChange" => if early_change { 1 } else { 0 } },
            },
            lzw_bytes,
        ));
        builder.draw("Im1", img, 128.0);
        let (doc, _) = builder.finish(Dictionary::new());
        let decoded = {
            let pdfium = crate::pdf_engine::get_pdfium().unwrap();
            pdfium_decode::decode_image_via_pdfium(pdfium.bindings(), &doc, img, false)
        };
        let Some((pdfium_decode::DecodedPixels::Rgb(pdfium_px), dw, dh)) = decoded else {
            panic!("expected RGB from PDFium");
        };
        assert_eq!((dw, dh), (w, h));
        assert_eq!(
            pdfium_px, raw_rgb,
            "PDFium mismatch for early_change={early_change}"
        );
    }
}

#[test]
fn lzw_fail_closed_on_corrupt_truncated_bomb_and_invalid_early_change() {
    // 1. Truncated stream (missing EOD 257).
    let valid = lzw::encode_pdf_lzw(b"hello world hello world", true, true);
    let truncated = &valid[..valid.len() - 2];
    assert_eq!(
        lzw::decompress_pdf_lzw(truncated, true, 1024),
        Err(lzw::LzwError::Truncated)
    );

    // 2. Invalid code (> next_code): CLEAR (256), then code 300 (9-bit).
    // 256 = 0b100000000, 300 = 0b100101100 -> 18 bits: 10000000 01001011 00000000
    let invalid_code = [0b10000000u8, 0b01001011, 0b00000000];
    assert_eq!(
        lzw::decompress_pdf_lzw(&invalid_code, true, 1024),
        Err(lzw::LzwError::InvalidCode)
    );

    // 3. KwKwK without prev_code: CLEAR (256), then code 258 (next_code right after CLEAR).
    // 256 = 0b100000000, 258 = 0b100000010 -> 10000000 01000000 10000000
    let bad_kwkwk = [0b10000000u8, 0b01000000, 0b10000000];
    assert_eq!(
        lzw::decompress_pdf_lzw(&bad_kwkwk, true, 1024),
        Err(lzw::LzwError::InvalidCode)
    );

    // 4. Bomb exceeding max_out.
    let repetitive = vec![b'A'; 4096];
    let encoded_bomb = lzw::encode_pdf_lzw(&repetitive, true, true);
    assert_eq!(
        lzw::decompress_pdf_lzw(&encoded_bomb, true, 512),
        Err(lzw::LzwError::LimitExceeded)
    );

    // 5. cleanup::convert_lzw_to_flate skips invalid EarlyChange=2, truncated LZW, and
    //    streams where Flate is not strictly smaller than LZW.
    let mut doc = Document::with_version("1.7");
    let bad_ec = doc.add_object(Stream::new(
        dictionary! {
            "Filter" => "LZWDecode",
            "DecodeParms" => dictionary! { "EarlyChange" => 2 },
        },
        lzw::encode_pdf_lzw(&vec![b'X'; 2000], true, true),
    ));
    let trunc_id = doc.add_object(Stream::new(
        dictionary! { "Filter" => "LZWDecode" },
        truncated.to_vec(),
    ));
    let tiny_id = doc.add_object(Stream::new(
        dictionary! { "Filter" => "LZWDecode" },
        lzw::encode_pdf_lzw(b"A", true, true),
    ));
    assert_eq!(cleanup::convert_lzw_to_flate(&mut doc), 0);
    for id in [bad_ec, trunc_id, tiny_id] {
        let Object::Stream(s) = &doc.objects[&id] else {
            panic!()
        };
        assert_eq!(name(&s.dict, b"Filter"), Some(&b"LZWDecode"[..]));
    }
}

#[test]
fn lzw_predictor_preservation_and_undo_round_trip() {
    // Unit-test undo_predictor across TIFF 2 and all 5 PNG filter tags (0..=4) + fail-closed cases.
    let raw_rows: Vec<u8> = (0..240).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect();
    let tiff_encoded = apply_tiff_predictor_2(&raw_rows, 20, 3);
    let tiff_parms = lzw::ResolvedPredictor {
        predictor: 2,
        colors: 3,
        bits_per_component: 8,
        columns: 20,
    };
    assert_eq!(
        lzw::undo_predictor(&tiff_encoded, &tiff_parms, 1024).unwrap(),
        raw_rows
    );
    // Truncated TIFF row fails closed.
    assert_eq!(
        lzw::undo_predictor(&tiff_encoded[..tiff_encoded.len() - 1], &tiff_parms, 1024),
        Err(lzw::PredictorError::TruncatedRow)
    );

    // PNG Up predictor round-trip + invalid tag 5 fail-closed.
    let png_up = apply_png_up_predictor(&raw_rows, 60);
    let png_parms = lzw::ResolvedPredictor {
        predictor: 12,
        colors: 3,
        bits_per_component: 8,
        columns: 20,
    };
    assert_eq!(
        lzw::undo_predictor(&png_up, &png_parms, 1024).unwrap(),
        raw_rows
    );
    let mut bad_tag = png_up.clone();
    bad_tag[0] = 5;
    assert_eq!(
        lzw::undo_predictor(&bad_tag, &png_parms, 1024),
        Err(lzw::PredictorError::InvalidPngFilterTag(5))
    );

    // Full LZW -> Flate conversion preserving PNG Predictor 12 AND TIFF Predictor 2 with
    // indirect DecodeParms and EarlyChange=0, verified bit-exact via decompress_stream_strict AND PDFium!
    let w = 64usize;
    let h = 64usize;
    let mut grad_rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            grad_rgb.push(((x * 4) & 0xFF) as u8);
            grad_rgb.push(((y * 4) & 0xFF) as u8);
            grad_rgb.push((((x + y) * 2) & 0xFF) as u8);
        }
    }
    let png_predicted = apply_png_up_predictor(&grad_rgb, w * 3);
    let lzw_png_stream = lzw::encode_pdf_lzw(&png_predicted, false, true);
    let tiff_predicted = apply_tiff_predictor_2(&grad_rgb, w, 3);
    let lzw_tiff_stream = lzw::encode_pdf_lzw(&tiff_predicted, true, true);

    let mut builder = Builder::new();
    let ec_zero = builder.add(Object::Integer(0));
    let pred_12 = builder.add(Object::Integer(12));
    let indirect_png_parms = builder.add(dictionary! {
        "Predictor" => pred_12,
        "Colors" => 3,
        "BitsPerComponent" => 8,
        "Columns" => w as i64,
        "EarlyChange" => ec_zero,
    });
    let img_png = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "LZW",
            "DecodeParms" => indirect_png_parms,
        },
        lzw_png_stream,
    ));
    let img_tiff = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "LZWDecode",
            "DecodeParms" => dictionary! {
                "Predictor" => 2,
                "Colors" => 3,
                "BitsPerComponent" => 8,
                "Columns" => w as i64,
                "EarlyChange" => 1,
            },
        },
        lzw_tiff_stream,
    ));
    builder.draw("Im1", img_png, 144.0);
    builder.draw("Im2", img_tiff, 144.0);
    let (mut doc, _) = builder.finish(Dictionary::new());

    // Use lossless settings so images::run does not rewrite them; cleanup::convert_lzw_to_flate does!
    let mut cfg = settings();
    cfg.color = image_settings(false, ImageCompression::Retain);
    cfg.gray = image_settings(false, ImageCompression::Retain);
    let report = run_optimize(&mut doc, &cfg);
    assert_eq!(report.lzw_streams_converted, 2);

    for (id, expected_pred) in [(img_png, 12), (img_tiff, 2)] {
        let Object::Stream(st) = &doc.objects[&id] else {
            panic!()
        };
        assert_eq!(name(&st.dict, b"Filter"), Some(&b"FlateDecode"[..]));
        let parms = st.dict.get(b"DecodeParms").unwrap().as_dict().unwrap();
        assert_eq!(int(parms, b"Predictor"), Some(expected_pred));
        assert!(!parms.has(b"EarlyChange"));
        // Bit-exact via our strict decoder:
        let decoded = filters::decompress_stream_strict(&doc, st, 1 << 20).unwrap();
        assert_eq!(decoded, grad_rgb);
        // Bit-exact via PDFium:
        let pdf_decoded = {
            let pdfium = crate::pdf_engine::get_pdfium().unwrap();
            pdfium_decode::decode_image_via_pdfium(pdfium.bindings(), &doc, id, false)
        };
        let Some((pdfium_decode::DecodedPixels::Rgb(pdf_px), dw, dh)) = pdf_decoded else {
            panic!()
        };
        assert_eq!((dw, dh), (w as u32, h as u32));
        assert_eq!(pdf_px, grad_rgb);
    }
}

#[test]
fn indirect_filter_and_decode_parms_work_across_images_walk_and_cleanup() {
    // 1. Flate image with indirect Filter (/Fl) and indirect DecodeParms (PNG Predictor 12) + indirect scalars.
    let w = 600usize;
    let h = 600usize;
    let raw_rgb = noise(w * h * 3, 41);
    let predicted = apply_png_up_predictor(&raw_rgb, w * 3);
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&predicted, 6);

    let mut builder = Builder::new();
    let filter_ref = builder.add(Object::Name(b"Fl".to_vec()));
    let pred_ref = builder.add(Object::Integer(12));
    let cols_ref = builder.add(Object::Integer(w as i64));
    let parms_ref = builder.add(dictionary! {
        "Predictor" => pred_ref,
        "Colors" => 3,
        "BitsPerComponent" => 8,
        "Columns" => cols_ref,
    });
    let img = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => filter_ref,
            "DecodeParms" => parms_ref,
        },
        compressed,
    ));
    let unused = builder.add(rgb_image(20, 20, 42));
    builder.draw("Im1", img, 144.0); // 600 px over 2 in = 300 ppi -> resamples to 300x300
    builder.list("ImUnused", unused);
    let (mut doc, page) = builder.finish(Dictionary::new());

    // Wrap the page content stream in abbreviated /Fl + indirect DecodeParms so walk & cleanup exercise it!
    let cid = doc.get_page_contents(page)[0];
    let c_parms = doc.add_object(dictionary! { "Predictor" => 1 });
    if let Object::Stream(cs) = doc.objects.get_mut(&cid).unwrap() {
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&cs.content, 6);
        cs.dict.set("Filter", Object::Name(b"Fl".to_vec()));
        cs.dict.set("DecodeParms", c_parms);
        cs.set_content(packed);
    }

    let report = run_optimize(&mut doc, &settings());
    assert_eq!(size(&doc, img), (300, 300, b"DCTDecode".to_vec()));
    assert_eq!(report.images_resampled, 1);
    assert_eq!(report.unused_xobjects, 1);

    // Cyclic DecodeParms dictionary (10 0 obj << /A 10 0 R >>) MUST fail closed without stack overflow!
    let mut cyc_doc = Document::with_version("1.7");
    let cyc_id = cyc_doc.new_object_id();
    cyc_doc
        .objects
        .insert(cyc_id, Object::Dictionary(dictionary! { "A" => cyc_id }));
    let cyc_stream_dict = dictionary! {
        "Filter" => "FlateDecode",
        "DecodeParms" => cyc_id,
    };
    assert!(filters::resolve_filters_and_parms(&cyc_doc, &cyc_stream_dict).is_none());

    // Direct nested dictionary with indirect scalar inside DecodeParms is also materialized safely.
    let inner_val = cyc_doc.add_object(Object::Integer(42));
    let nested_dict = dictionary! {
        "Filter" => "FlateDecode",
        "DecodeParms" => dictionary! { "Nested" => dictionary! { "X" => inner_val } },
    };
    let resolved = filters::resolve_filters_and_parms(&cyc_doc, &nested_dict).unwrap();
    let nested = resolved[0]
        .1
        .as_ref()
        .unwrap()
        .get(b"Nested")
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(int(nested, b"X"), Some(42));
}

#[test]
fn ccitt_encode_g4_round_trips_through_pdfium() {
    let mut cases: Vec<(&str, usize, usize, Vec<u8>)> = vec![
        ("all_white", 64, 32, vec![255; 64 * 32]),
        ("all_black", 64, 32, vec![0; 64 * 32]),
        (
            "checkerboard",
            33,
            19,
            (0..19)
                .flat_map(|y| (0..33).map(move |x| if (x + y) % 2 == 0 { 255 } else { 0 }))
                .collect(),
        ),
        // >2560px white and black runs (width = 3000) to exercise extended makeup codes.
        (
            "long_runs_over_2560",
            3000,
            6,
            [
                vec![255; 3000],
                vec![0; 3000],
                [vec![255; 2700], vec![0; 300]].concat(),
                [vec![0; 2700], vec![255; 300]].concat(),
                [vec![255; 100], vec![0; 2600], vec![255; 300]].concat(),
                [vec![0; 100], vec![255; 2600], vec![0; 300]].concat(),
            ]
            .concat(),
        ),
        // Text-like strokes and blocks.
        (
            "text_like",
            127,
            64,
            (0..64)
                .flat_map(|y| {
                    (0..127).map(move |x| {
                        let glyph = (y % 12 < 8)
                            && (x % 10 < 7)
                            && ((x % 10 == 0) || (y % 12 == 0) || (x + y) % 5 == 0);
                        if glyph {
                            0
                        } else {
                            255
                        }
                    })
                })
                .collect(),
        ),
    ];
    // Odd widths 1..=33.
    for w in [1usize, 3, 7, 9, 13, 17, 31, 33] {
        let h = 11;
        let px: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).map(move |x| if (x * 3 + y * 5) % 4 < 2 { 0 } else { 255 }))
            .collect();
        cases.push(("odd_width", w, h, px));
    }

    for (label, w, h, expected) in cases {
        let g4 = ccitt::encode_g4(&expected, w, h).unwrap();
        let mut builder = Builder::new();
        let img = builder.add(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => w as i64,
                "Height" => h as i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
                "Filter" => "CCITTFaxDecode",
                "DecodeParms" => dictionary! {
                    "K" => -1,
                    "EndOfBlock" => true,
                    "BlackIs1" => false,
                    "Columns" => w as i64,
                    "Rows" => h as i64,
                },
            },
            g4,
        ));
        builder.draw("Im1", img, w as f64);
        let (doc, _) = builder.finish(Dictionary::new());
        let decoded_res = {
            let pdfium = crate::pdf_engine::get_pdfium().unwrap();
            pdfium_decode::decode_image_via_pdfium(pdfium.bindings(), &doc, img, true)
        };
        let Some((pdfium_decode::DecodedPixels::Gray(decoded), dw, dh)) = decoded_res else {
            panic!("{label} ({w}x{h}): expected Gray");
        };
        assert_eq!((dw as usize, dh as usize), (w, h));
        assert_eq!(
            decoded, expected,
            "CCITT G4 round-trip mismatch on {label} ({w}x{h})"
        );
    }
}

/// Builds a 1-bit grayscale pattern with enough detail that downsampling shrinks it cleanly.
fn mono_pattern(w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![255u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let block = ((x / 8) + (y / 8)) % 2 == 0;
            let stripe = (x % 3 == 0 && y % 5 < 3) || (y % 16 < 2);
            if block && stripe {
                out[y * w + x] = 0;
            }
        }
    }
    out
}

#[test]
fn ccitt_g4_inverted_decode_and_1bit_monochrome_thresholds() {
    // 1. 600 ppi CCITT G4 (600x600 drawn in 72x72 pt = 1x1 in -> 600 ppi).
    //    On standard preset (gray 150/225 -> derived mono 300/450), downsamples 600 -> 300 px
    //    and encodes strictly as 1-bit lossless (CCITTFaxDecode or FlateDecode, NEVER DCTDecode).
    let raw_600 = mono_pattern(600, 600);
    let g4_600 = ccitt::encode_g4(&raw_600, 600, 600).unwrap();

    let mut builder = Builder::new();
    let img_600 = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 600,
            "Height" => 600,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 1,
            "Filter" => "CCF",
            "DecodeParms" => dictionary! {
                "K" => -1,
                "EndOfBlock" => true,
                "BlackIs1" => false,
                "Columns" => 600,
                "Rows" => 600,
            },
        },
        g4_600,
    ));
    // 2. 300 ppi CCITT G4 (300x300 in 72x72 pt = 300 ppi <= mono_above 450): NOT downsampled!
    let raw_300 = mono_pattern(300, 300);
    let g4_300 = ccitt::encode_g4(&raw_300, 300, 300).unwrap();
    let img_300 = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 300,
            "Height" => 300,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 1,
            "Filter" => "CCITTFaxDecode",
            "DecodeParms" => dictionary! {
                "K" => -1,
                "EndOfBlock" => true,
                "BlackIs1" => false,
                "Columns" => 300,
                "Rows" => 300,
            },
        },
        g4_300,
    ));
    // 3. 600 ppi CCITT G3 (1-D Modified Huffman, /K 0): alternating all-white & all-black rows.
    //    White run 600 = makeup 576 (01101000, 8b) + term 24 (0101000, 7b).
    //    Black run 600 = white term 0 (00110101, 8b) + black makeup 576 (0000001101101, 13b) + black term 24 (00000010111, 11b).
    let g3_600 = {
        let mut out = Vec::new();
        let mut buf = 0u32;
        let mut bits = 0u32;
        let mut push_bits = |code: u32, len: u32| {
            buf = (buf << len) | code;
            bits += len;
            while bits >= 8 {
                bits -= 8;
                out.push(((buf >> bits) & 0xFF) as u8);
            }
        };
        for y in 0..600usize {
            if (y / 4) % 2 == 0 {
                // White run 600 = 576 + 24
                push_bits(0b01101000, 8);
                push_bits(0b0101000, 7);
            } else {
                // White 0 + Black run 600 = 576 + 24
                push_bits(0b00110101, 8);
                push_bits(0b0000001101101, 13);
                push_bits(0b00000010111, 11);
            }
        }
        if bits > 0 {
            out.push(((buf << (8 - bits)) & 0xFF) as u8);
        }
        out
    };
    let img_g3 = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 600,
            "Height" => 600,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 1,
            "Filter" => "CCITTFaxDecode",
            "DecodeParms" => dictionary! {
                "K" => 0,
                "EndOfLine" => false,
                "EncodedByteAlign" => false,
                "EndOfBlock" => false,
                "BlackIs1" => false,
                "Columns" => 600,
                "Rows" => 600,
            },
        },
        g3_600,
    ));
    // 4. 600 ppi CCITT G4 with inverted /Decode [1 0]: polarity must be preserved visually!
    let inv_source: Vec<u8> = raw_600.iter().map(|&p| 255 - p).collect();
    let g4_inv = ccitt::encode_g4(&inv_source, 600, 600).unwrap();
    let img_inv = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 600,
            "Height" => 600,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 1,
            "Decode" => vec![1.into(), 0.into()],
            "Filter" => "CCITTFaxDecode",
            "DecodeParms" => dictionary! {
                "K" => -1,
                "EndOfBlock" => true,
                "BlackIs1" => false,
                "Columns" => 600,
                "Rows" => 600,
            },
        },
        g4_inv,
    ));

    builder.draw("Im600", img_600, 72.0);
    builder.draw("Im300", img_300, 72.0);
    builder.draw("ImG3", img_g3, 72.0);
    builder.draw("ImInv", img_inv, 72.0);
    let (mut doc, _) = builder.finish(Dictionary::new());

    let (before_rgb, _, _) = render_doc_page0(&mut doc);
    let report = run_optimize(&mut doc, &settings());
    let (after_rgb, _, _) = render_doc_page0(&mut doc);

    // 600 ppi images downsampled to 300x300, 1-bit lossless (never DCTDecode).
    for id in [img_600, img_g3, img_inv] {
        let (w, h, filter) = size(&doc, id);
        assert_eq!((w, h), (300, 300));
        assert!(
            filter == b"CCITTFaxDecode" || filter == b"FlateDecode",
            "unexpected mono filter: {:?}",
            String::from_utf8_lossy(&filter)
        );
        let Object::Stream(st) = &doc.objects[&id] else {
            panic!()
        };
        assert_eq!(int(&st.dict, b"BitsPerComponent"), Some(1));
    }
    // 300 ppi image NOT downsampled or degraded.
    assert_eq!(size(&doc, img_300).0, 300);
    assert_eq!(size(&doc, img_300).1, 300);
    assert_eq!(report.images_resampled, 3);

    // Verify polarity & visual parity via PDFium render!
    let mae = rgb_mae(&before_rgb, &after_rgb);
    assert!(mae < 0.08, "CCITT visual MAE too high: {mae}");
}

/// Builds a minimal valid JBIG2 segment header (sequential organization, short page assoc).
fn jbig2_segment(seg_num: u32, seg_type: u8, refs: &[u8], page_assoc: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&seg_num.to_be_bytes());
    out.push(seg_type & 0x3F);
    out.push((refs.len() as u8) << 5);
    out.extend_from_slice(refs);
    out.push(page_assoc);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// Builds a valid JBIG2 image with an indirect `/JBIG2Globals` stream (Page Info + Immediate
/// Lossless MMR Generic Region referencing global segment 0).
fn make_jbig2_with_globals(gray: &[u8], w: u32, h: u32) -> (Vec<u8>, Vec<u8>) {
    // Global segment 0 (page_association = 0): Extension / Comment (type 62, reserved no-op)
    // so /JBIG2Globals is a valid non-empty global stream that PDFium parses alongside the page.
    let globals = jbig2_segment(0, 62, &[], 0, &[0x00, 0x00, 0x00, 0x00]);

    // Page stream (page_association = 1):
    // Segment 1: Page Information (type 48)
    let mut page_info = Vec::new();
    page_info.extend_from_slice(&w.to_be_bytes());
    page_info.extend_from_slice(&h.to_be_bytes());
    page_info.extend_from_slice(&0u32.to_be_bytes()); // x res
    page_info.extend_from_slice(&0u32.to_be_bytes()); // y res
    page_info.push(0x01); // lossless
    page_info.extend_from_slice(&0u16.to_be_bytes()); // striping

    // Segment 2: Immediate Lossless Generic Region (type 39), MMR=1.
    // JBIG2 MMR uses 0=white, 1=black (same T.6 polarity as ccitt::encode_g4!).
    let mmr = ccitt::encode_g4(gray, w as usize, h as usize).unwrap();
    let mut gen_region = Vec::new();
    gen_region.extend_from_slice(&w.to_be_bytes());
    gen_region.extend_from_slice(&h.to_be_bytes());
    gen_region.extend_from_slice(&0u32.to_be_bytes()); // x
    gen_region.extend_from_slice(&0u32.to_be_bytes()); // y
    gen_region.push(0x00); // OR combine
    gen_region.push(0x01); // MMR = 1
    gen_region.extend_from_slice(&mmr);

    let mut page_data = Vec::new();
    page_data.extend_from_slice(&jbig2_segment(1, 48, &[], 1, &page_info));
    page_data.extend_from_slice(&jbig2_segment(2, 39, &[], 1, &gen_region));
    page_data.extend_from_slice(&jbig2_segment(3, 49, &[], 1, &[])); // End of Page
    (globals, page_data)
}

#[test]
fn jbig2_with_indirect_globals_downsampled_and_verified() {
    let raw_600 = mono_pattern(600, 600);
    let (globals_bytes, jbig2_bytes) = make_jbig2_with_globals(&raw_600, 600, 600);
    let mut builder = Builder::new();
    let globals_id = builder.add(Stream::new(Dictionary::new(), globals_bytes));
    let parms_id = builder.add(dictionary! { "JBIG2Globals" => globals_id });
    let img = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 600,
            "Height" => 600,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 1,
            "Filter" => "JBIG2Decode",
            "DecodeParms" => parms_id,
        },
        jbig2_bytes,
    ));
    builder.draw("ImJB2", img, 72.0); // 600 ppi -> 300 ppi
    let (mut doc, _) = builder.finish(Dictionary::new());

    let decoded = {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let (pdfium_decode::DecodedPixels::Gray(decoded), dw, dh) =
            pdfium_decode::decode_image_via_pdfium(pdfium.bindings(), &doc, img, true).unwrap()
        else {
            panic!("expected Gray from JBIG2");
        };
        assert_eq!((dw, dh), (600, 600));
        decoded
    };
    assert_eq!(decoded, raw_600);

    // Now optimize: 600 ppi -> 300 ppi 1-bit lossless.
    let (before_rgb, _, _) = render_doc_page0(&mut doc);
    let report = run_optimize(&mut doc, &settings());
    let (after_rgb, _, _) = render_doc_page0(&mut doc);

    assert_eq!(report.images_resampled, 1);
    let (w, h, filter) = size(&doc, img);
    assert_eq!((w, h), (300, 300));
    assert!(filter == b"CCITTFaxDecode" || filter == b"FlateDecode");
    assert!(rgb_mae(&before_rgb, &after_rgb) < 0.08);
}

/// Builds a minimal valid ISO 15444-1 JP2 file (with `colr` box and 0-level J2K codestream
/// padded with a standard COM marker so downsampled JPEG is strictly smaller).
fn make_minimal_jp2(w: u32, h: u32, comps: u16, com_pad: usize) -> Vec<u8> {
    fn box_wrap(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let len = (8 + body.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(body);
        out
    }

    // J2K codestream
    let mut cs = Vec::new();
    cs.extend_from_slice(&[0xFF, 0x4F]); // SOC
                                         // SIZ
    let lsiz = 38u16 + 3 * comps;
    cs.extend_from_slice(&[0xFF, 0x51]);
    cs.extend_from_slice(&lsiz.to_be_bytes());
    cs.extend_from_slice(&0u16.to_be_bytes()); // Rsiz
    cs.extend_from_slice(&w.to_be_bytes());
    cs.extend_from_slice(&h.to_be_bytes());
    cs.extend_from_slice(&0u32.to_be_bytes()); // XOsiz
    cs.extend_from_slice(&0u32.to_be_bytes()); // YOsiz
    cs.extend_from_slice(&w.to_be_bytes()); // XTsiz
    cs.extend_from_slice(&h.to_be_bytes()); // YTsiz
    cs.extend_from_slice(&0u32.to_be_bytes()); // XTOsiz
    cs.extend_from_slice(&0u32.to_be_bytes()); // YTOsiz
    cs.extend_from_slice(&comps.to_be_bytes());
    for _ in 0..comps {
        cs.extend_from_slice(&[7, 1, 1]); // 8-bit unsigned, subsampling 1x1
    }
    // COD (0 decomposition levels, 5-3 reversible)
    cs.extend_from_slice(&[
        0xFF, 0x52, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x04, 0x04, 0x00, 0x01,
    ]);
    // QCD (no quantization, 2 guard bits, exponent 8)
    cs.extend_from_slice(&[0xFF, 0x5C, 0x00, 0x04, 0x40, 0x40]);
    // Optional COM padding so stream size exceeds downsampled JPEG
    if com_pad > 0 {
        let mut remaining = com_pad;
        while remaining > 0 {
            let chunk = remaining.min(30_000);
            let lcom = (4 + chunk) as u16;
            cs.extend_from_slice(&[0xFF, 0x64]);
            cs.extend_from_slice(&lcom.to_be_bytes());
            cs.extend_from_slice(&1u16.to_be_bytes()); // Latin
            cs.extend(std::iter::repeat_n(b'P', chunk));
            remaining -= chunk;
        }
    }
    // SOT + SOD + empty packet (1 byte 0x00 -> mid-gray 128) + EOC
    let psot: u32 = 12 + 2 + 1;
    cs.extend_from_slice(&[0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00]);
    cs.extend_from_slice(&psot.to_be_bytes());
    cs.extend_from_slice(&[0x00, 0x01]);
    cs.extend_from_slice(&[0xFF, 0x93, 0x00]); // SOD + empty packet
    cs.extend_from_slice(&[0xFF, 0xD9]); // EOC

    // JP2 container
    let mut jp2 = Vec::new();
    // Signature box
    jp2.extend_from_slice(&[
        0x00, 0x00, 0x00, 0x0C, b'j', b'P', b' ', b' ', 0x0D, 0x0A, 0x87, 0x0A,
    ]);
    // File type box
    jp2.extend_from_slice(&box_wrap(b"ftyp", b"jp2 \x00\x00\x00\x00jp2 "));
    // ihdr
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&comps.to_be_bytes());
    ihdr.extend_from_slice(&[7, 7, 0, 0]); // 8-bit, C=7, UnkC=0, IPR=0
                                           // colr: EnumCS 16 (sRGB) or 17 (Grayscale)
    let enum_cs: u32 = if comps == 1 { 17 } else { 16 };
    let mut colr = vec![1, 0, 0];
    colr.extend_from_slice(&enum_cs.to_be_bytes());
    let mut jp2h = Vec::new();
    jp2h.extend_from_slice(&box_wrap(b"ihdr", &ihdr));
    jp2h.extend_from_slice(&box_wrap(b"colr", &colr));
    jp2.extend_from_slice(&box_wrap(b"jp2h", &jp2h));
    jp2.extend_from_slice(&box_wrap(b"jp2c", &cs));
    jp2
}

#[test]
fn jpx_with_and_without_colorspace_and_smask_in_data_skip() {
    let jp2_rgb = make_minimal_jp2(600, 600, 3, 25_000);
    let jp2_gray = make_minimal_jp2(600, 600, 1, 25_000);

    let mut builder = Builder::new();
    // 1. JPX with explicit /ColorSpace /DeviceRGB.
    let jpx_with_cs = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 600,
            "Height" => 600,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "JPXDecode",
        },
        jp2_rgb.clone(),
    ));
    // 2. JPX WITHOUT /ColorSpace (ISO 32000-1 §8.9.5 allows omitting CS for JPX).
    let jpx_no_cs = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 600,
            "Height" => 600,
            "Filter" => "JPXDecode",
        },
        jp2_gray,
    ));
    // 3. JPX with /SMaskInData 1 -> MUST be skipped fail-closed!
    let jpx_smask_in_data = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 600,
            "Height" => 600,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "SMaskInData" => 1,
            "Filter" => "JPXDecode",
        },
        jp2_rgb,
    ));

    builder.draw("ImJpx1", jpx_with_cs, 144.0); // 300 ppi -> 150 ppi (300x300)
    builder.draw("ImJpx2", jpx_no_cs, 144.0);
    builder.draw("ImJpx3", jpx_smask_in_data, 144.0);
    let (mut doc, _) = builder.finish(Dictionary::new());

    let (before_rgb, _, _) = render_doc_page0(&mut doc);
    let report = run_optimize(&mut doc, &settings());
    let (after_rgb, _, _) = render_doc_page0(&mut doc);

    assert_eq!(size(&doc, jpx_with_cs), (300, 300, b"DCTDecode".to_vec()));
    assert_eq!(size(&doc, jpx_no_cs), (300, 300, b"DCTDecode".to_vec()));
    // /SMaskInData 1 untouched!
    assert_eq!(
        size(&doc, jpx_smask_in_data),
        (600, 600, b"JPXDecode".to_vec())
    );
    assert_eq!(report.images_resampled, 2);
    assert!(rgb_mae(&before_rgb, &after_rgb) < 0.02);
}

#[test]
fn cmyk_flate_preserves_colorspace_and_jpeg_converts_to_srgb() {
    let w = 600usize;
    let h = 600usize;
    // Smooth CMYK gradient (C, M, Y, K) so JPEG & Flate visual parity is easy to verify.
    let mut cmyk = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            cmyk.push(((x * 255) / w) as u8);
            cmyk.push(((y * 255) / h) as u8);
            cmyk.push((((x + y) * 127) / (w + h)) as u8);
            cmyk.push(20);
        }
    }
    let cmyk_flate = miniz_oxide::deflate::compress_to_vec_zlib(&cmyk, 6);

    // 1. Flate mode preserves /DeviceCMYK AND /ICCBased(4) intact!
    let mut builder = Builder::new();
    let dev_cmyk = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceCMYK",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        cmyk_flate.clone(),
    ));
    let icc_profile = builder.add(Stream::new(
        dictionary! { "N" => 4, "Alternate" => "DeviceCMYK" },
        vec![0u8; 128],
    ));
    let icc_cmyk = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => vec![Object::Name(b"ICCBased".to_vec()), Object::Reference(icc_profile)],
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        cmyk_flate.clone(),
    ));
    builder.draw("ImCmyk", dev_cmyk, 144.0);
    builder.draw("ImIcc", icc_cmyk, 144.0);
    let (mut doc_flate, _) = builder.finish(Dictionary::new());
    let mut doc_jpeg = doc_flate.clone();

    let (before_rgb, _, _) = render_doc_page0(&mut doc_flate);
    let mut flate_cfg = settings();
    flate_cfg.color = image_settings(true, ImageCompression::Flate);
    let report_flate = run_optimize(&mut doc_flate, &flate_cfg);
    let (after_flate_rgb, _, _) = render_doc_page0(&mut doc_flate);

    assert_eq!(report_flate.images_resampled, 2);
    assert_eq!(
        size(&doc_flate, dev_cmyk),
        (300, 300, b"FlateDecode".to_vec())
    );
    assert_eq!(
        size(&doc_flate, icc_cmyk),
        (300, 300, b"FlateDecode".to_vec())
    );
    let Object::Stream(s1) = &doc_flate.objects[&dev_cmyk] else {
        panic!()
    };
    assert_eq!(name(&s1.dict, b"ColorSpace"), Some(&b"DeviceCMYK"[..]));
    let Object::Stream(s2) = &doc_flate.objects[&icc_cmyk] else {
        panic!()
    };
    assert!(matches!(s2.dict.get(b"ColorSpace"), Ok(Object::Array(_))));
    assert!(rgb_mae(&before_rgb, &after_flate_rgb) < 0.02);

    // 2. JPEG mode converts CMYK via PDFium to /DeviceRGB + DCTDecode with visual parity!
    let report_jpeg = run_optimize(&mut doc_jpeg, &settings());
    let (after_jpeg_rgb, _, _) = render_doc_page0(&mut doc_jpeg);
    assert_eq!(report_jpeg.images_resampled, 2);
    for id in [dev_cmyk, icc_cmyk] {
        assert_eq!(size(&doc_jpeg, id), (300, 300, b"DCTDecode".to_vec()));
        let Object::Stream(s) = &doc_jpeg.objects[&id] else {
            panic!()
        };
        assert_eq!(name(&s.dict, b"ColorSpace"), Some(&b"DeviceRGB"[..]));
    }
    assert!(rgb_mae(&before_rgb, &after_jpeg_rgb) < 0.03);
}

#[test]
fn lab_and_indexed_4bit_8bit_images_optimized_with_visual_parity() {
    let w = 600usize;
    let h = 600usize;

    // 1. /Lab 8-bit image
    let mut lab_px = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            lab_px.push(((x * 200) / w + 30) as u8);
            lab_px.push(((y * 120) / h + 60) as u8);
            lab_px.push(128);
        }
    }
    // 2. /Indexed 4-bit (16-color smooth RGB gradient palette, dithered so Flate isn't trivially tiny)
    let mut palette_16 = Vec::with_capacity(16 * 3);
    for i in 0..16u8 {
        palette_16.push(i * 17);
        palette_16.push(255 - i * 17);
        palette_16.push(64 + i * 10);
    }
    let dither = noise(w * h, 61);
    let mut idx4_packed = Vec::with_capacity((w / 2) * h);
    for y in 0..h {
        for x in (0..w).step_by(2) {
            let base = ((x * 14) / w) as u8;
            let i0 = (base + (dither[y * w + x] & 1)).min(15);
            let i1 = (base + (dither[y * w + x + 1] & 1)).min(15);
            idx4_packed.push((i0 << 4) | i1);
        }
    }
    // 3. /Indexed 8-bit (256-color RGB palette)
    let mut palette_256 = Vec::with_capacity(256 * 3);
    for i in 0..=255u8 {
        palette_256.push(i);
        palette_256.push(255 - i);
        palette_256.push(i.wrapping_mul(3));
    }
    let idx8: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| ((x * 255 / w) ^ (y * 255 / h)) as u8))
        .collect();

    let mut builder = Builder::new();
    let lab_cs = vec![
        Object::Name(b"Lab".to_vec()),
        Object::Dictionary(dictionary! {
            "WhitePoint" => vec![Object::Real(0.9505), Object::Real(1.0), Object::Real(1.089)],
            "Range" => vec![(-128).into(), 127.into(), (-128).into(), 127.into()],
        }),
    ];
    let lab_img = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => lab_cs,
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&lab_px, 6),
    ));
    let idx4_cs = vec![
        Object::Name(b"Indexed".to_vec()),
        Object::Name(b"DeviceRGB".to_vec()),
        Object::Integer(15),
        Object::String(palette_16, lopdf::StringFormat::Hexadecimal),
    ];
    let idx4_img = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => idx4_cs,
            "BitsPerComponent" => 4,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&idx4_packed, 6),
    ));
    let idx8_cs = vec![
        Object::Name(b"Indexed".to_vec()),
        Object::Name(b"DeviceRGB".to_vec()),
        Object::Integer(255),
        Object::String(palette_256, lopdf::StringFormat::Hexadecimal),
    ];
    let idx8_img = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => idx8_cs,
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&idx8, 6),
    ));

    builder.draw("ImLab", lab_img, 144.0);
    builder.draw("ImIdx4", idx4_img, 144.0);
    builder.draw("ImIdx8", idx8_img, 144.0);
    let (mut doc, _) = builder.finish(Dictionary::new());

    let (before_rgb, _, _) = render_doc_page0(&mut doc);
    let report = run_optimize(&mut doc, &settings());
    let (after_rgb, _, _) = render_doc_page0(&mut doc);

    assert_eq!(report.images_resampled, 3);
    for id in [lab_img, idx4_img, idx8_img] {
        assert_eq!(size(&doc, id), (300, 300, b"DCTDecode".to_vec()));
    }
    assert!(rgb_mae(&before_rgb, &after_rgb) < 0.03);
}

/// Mutates a standard 3-component JPEG in place: replaces its SOF0 and SOS component IDs
/// `[1, 2, 3]` with `[b'R', b'G', b'B']`, producing an RGB-named JPEG.
fn patch_jpeg_component_ids_to_rgb(jpeg: &mut [u8]) {
    let mut i = 2usize;
    while i + 4 < jpeg.len() && jpeg[i] == 0xFF {
        let marker = jpeg[i + 1];
        if marker == 0xD9 {
            break;
        }
        let len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
        let base = i + 4;
        if matches!(marker, 0xC0..=0xC2) && base + 15 <= jpeg.len() {
            assert_eq!(jpeg[base + 5], 3);
            jpeg[base + 6] = b'R';
            jpeg[base + 9] = b'G';
            jpeg[base + 12] = b'B';
        } else if marker == 0xDA && base + 7 <= jpeg.len() {
            // SOS: Ns (1 byte) followed by Ns pairs of (Cs_k, Td_Ta_k).
            assert_eq!(jpeg[base], 3);
            jpeg[base + 1] = b'R';
            jpeg[base + 3] = b'G';
            jpeg[base + 5] = b'B';
            break;
        }
        i += 2 + len;
    }
}

#[test]
fn color_transform_0_and_rgb_named_jpegs_decoded_via_pdfium_without_channel_swap() {
    // Encode a 600x600 solid color where the raw Y/Cb/Cr values stored in the JPEG equal
    // (R=240, G=20, B=10) when interpreted as stored RGB (ColorTransform=0 / RGB-named)!
    // Specifically, if we pass YCbCr-equivalent RGB to JpegEncoder? No: we can verify directly
    // that whatever PDFium renders BEFORE optimization is rendered IDENTICALLY AFTER optimization
    // (with MAE < 0.02 — if the image crate had mis-decoded it as YCbCr or swapped R<->B, MAE
    // would be huge, > 0.25!).
    let w = 600u32;
    let h = 600u32;
    let mut samples = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            samples.push(if x < w / 2 { 235 } else { 30 });
            samples.push(if y < h / 2 { 40 } else { 210 });
            samples.push(20);
        }
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 98)
        .encode(&samples, w, h, image::ExtendedColorType::Rgb8)
        .unwrap();

    // Variant A: /ColorTransform 0 via indirect DecodeParms (and indirect scalar 0).
    let mut builder = Builder::new();
    let ct_zero = builder.add(Object::Integer(0));
    let ct_parms = builder.add(dictionary! { "ColorTransform" => ct_zero });
    let img_ct0 = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(w),
            "Height" => i64::from(h),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "DecodeParms" => ct_parms,
        },
        jpeg.clone(),
    ));

    // Variant B: RGB-named component IDs (`b"RGB"` in SOF0).
    let mut rgb_named_jpeg = jpeg;
    patch_jpeg_component_ids_to_rgb(&mut rgb_named_jpeg);
    let header_b = images::jpeg_header(&rgb_named_jpeg).unwrap();
    let dummy_stream = Stream::new(
        dictionary! { "Filter" => "DCTDecode" },
        rgb_named_jpeg.clone(),
    );
    assert!(!images::jpeg_reads_alike(&dummy_stream, 3, &header_b));
    let img_rgb_named = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(w),
            "Height" => i64::from(h),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        rgb_named_jpeg,
    ));

    builder.draw("ImCt0", img_ct0, 144.0);
    builder.draw("ImRgb", img_rgb_named, 144.0);
    let (mut doc, _) = builder.finish(Dictionary::new());

    let (before_rgb, _, _) = render_doc_page0(&mut doc);
    let report = run_optimize(&mut doc, &settings());
    let (after_rgb, _, _) = render_doc_page0(&mut doc);

    assert_eq!(report.images_resampled, 2);
    assert_eq!(size(&doc, img_ct0), (300, 300, b"DCTDecode".to_vec()));
    assert_eq!(size(&doc, img_rgb_named), (300, 300, b"DCTDecode".to_vec()));
    let mae = rgb_mae(&before_rgb, &after_rgb);
    assert!(
        mae < 0.02,
        "ColorTransform=0 / RGB-named JPEG color mismatch (MAE={mae})"
    );
}

#[test]
fn default_colorspace_remapped_image_skips_pdfium_color_conversion() {
    // A CMYK JPEG drawn under resources defining /DefaultCMYK MUST NOT take the PDFium
    // color-converting path (which cannot see the page's /Default* remapping).
    let w = 600usize;
    let h = 600usize;
    let cmyk = noise(w * h * 4, 77);
    let mut builder = Builder::new();
    let img = builder.add(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceCMYK",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&cmyk, 6),
    ));
    builder.draw("Im1", img, 144.0);
    let (mut doc, page) = builder.finish(Dictionary::new());
    // Attach /ColorSpace << /DefaultCMYK /DeviceCMYK >> to page /Resources.
    if let Object::Dictionary(page_dict) = doc.objects.get_mut(&page).unwrap() {
        if let Ok(Object::Dictionary(res)) = page_dict.get_mut(b"Resources") {
            res.set("ColorSpace", dictionary! { "DefaultCMYK" => "DeviceCMYK" });
        }
    }
    // Under JPEG target (which requires PDFium CMYK -> sRGB conversion), image is skipped!
    let report = run_optimize(&mut doc, &settings());
    assert_eq!(report.images_resampled, 0);
    assert_eq!(size(&doc, img), (600, 600, b"FlateDecode".to_vec()));
}

/// Creates an RGB Flate strip of size `w x h` tinted by `rgb` with realistic per-pixel
/// texture compressed at Flate level 1 so lossless stitching into a single Flate(9) stream
/// strictly shrinks total bytes while keeping each strip visually distinct.
fn solid_rgb_flate(w: i64, h: i64, rgb: [u8; 3]) -> Stream {
    let mut px = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let wave = (((x * 3 + y * 5) % 19) as u8).saturating_sub(9);
            px.push(rgb[0].saturating_add(wave));
            px.push(rgb[1].saturating_add(wave / 2));
            px.push(rgb[2].saturating_add(((x + y) % 11) as u8));
        }
    }
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w,
            "Height" => h,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        miniz_oxide::deflate::compress_to_vec_zlib(&px, 1),
    )
}

#[test]
fn contiguous_horizontal_and_vertical_strips_merge_and_pass_verify_copy() {
    let dir = tempfile::tempdir().unwrap();

    // Test all 4 orientations: HorizontalTopDown, HorizontalBottomUp, VerticalLeftRight, VerticalRightLeft.
    // Distinct colors per strip guarantee any flip/reorder fails verify_copy's PDFium pixel MAE check!
    let colors = [[220, 30, 30], [30, 200, 40], [30, 60, 220], [220, 190, 20]];

    for mode in ["h_top_down", "h_bottom_up", "v_left_right", "v_right_left"] {
        let mut builder = Builder::new();
        for (i, &rgb) in colors.iter().enumerate() {
            let (w, h, a, d, e, f) = match mode {
                "h_top_down" => (400, 100, 100.0, 25.0, 50.0, 400.0 - (i as f64 + 1.0) * 25.0),
                "h_bottom_up" => (400, 100, 100.0, 25.0, 50.0, 300.0 + (i as f64) * 25.0),
                "v_left_right" => (100, 400, 25.0, 100.0, 50.0 + (i as f64) * 25.0, 300.0),
                "v_right_left" => (
                    100,
                    400,
                    25.0,
                    100.0,
                    150.0 - (i as f64 + 1.0) * 25.0,
                    300.0,
                ),
                _ => unreachable!(),
            };
            let id = builder.add(solid_rgb_flate(w, h, rgb));
            let key = format!("S{i}");
            builder.xobjects.set(key.as_str(), id);
            builder
                .content
                .push_str(&format!("q {a} 0 0 {d} {e} {f} cm /{key} Do Q\n"));
        }
        let (mut doc, _) = builder.finish(Dictionary::new());
        let input = write_document(&mut doc, dir.path());
        let output = dir.path().join(format!("merged-{mode}.pdf"));

        // Use lossless preset (Flate/Retain, no downsample) -> tests strict <= 2.0/255.0 MAE in verify_copy!
        let mut lossless_cfg = settings();
        lossless_cfg.color = image_settings(false, ImageCompression::Retain);
        lossless_cfg.gray = image_settings(false, ImageCompression::Retain);
        let report = {
            let pdfium = crate::pdf_engine::get_pdfium().unwrap();
            write_optimized_copy(pdfium.bindings(), &input, None, &lossless_cfg, &output)
        }
        .unwrap_or_else(|err| panic!("{mode}: {err}"));
        assert_eq!(report.image_strips_merged, 4, "{mode}");
        assert_eq!(report.images_recompressed, 1, "{mode}");
        assert_eq!(report.images_resampled, 0, "{mode}");
        assert!(
            report.output_bytes < report.input_bytes,
            "{mode}: {report:?}"
        );

        // Also test JPEG downsampling preset -> tests resampled/JPEG <= 12.0/255.0 MAE in verify_copy!
        let output_jpg = dir.path().join(format!("merged-{mode}-jpg.pdf"));
        let report_jpg = {
            let pdfium = crate::pdf_engine::get_pdfium().unwrap();
            write_optimized_copy(pdfium.bindings(), &input, None, &settings(), &output_jpg)
        }
        .unwrap_or_else(|err| panic!("{mode} jpg: {err}"));
        assert_eq!(report_jpg.image_strips_merged, 4, "{mode} jpg");
    }

    // Test high-DPI JPEG strips merging into 1 downsampled JPEG & passing verify_copy!
    let mut builder = Builder::new();
    for (i, &rgb) in colors.iter().enumerate() {
        let mut px = Vec::with_capacity(400 * 100 * 3);
        for y in 0..100usize {
            for x in 0..400usize {
                px.push(rgb[0].saturating_sub(((x + y) % 16) as u8));
                px.push(rgb[1]);
                px.push(rgb[2]);
            }
        }
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 95)
            .encode(&px, 400, 100, image::ExtendedColorType::Rgb8)
            .unwrap();
        let id = builder.add(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 400,
                "Height" => 100,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            jpg,
        ));
        let key = format!("J{i}");
        builder.xobjects.set(key.as_str(), id);
        let f = 400.0 - (i as f64 + 1.0) * 24.0; // 400 px / (96/72 in) = 300 ppi -> 150 ppi
        builder
            .content
            .push_str(&format!("q 96 0 0 24 50 {f} cm /{key} Do Q\n"));
    }
    let (mut doc, _) = builder.finish(Dictionary::new());
    let input = write_document(&mut doc, dir.path());
    let output = dir.path().join("merged-jpeg.pdf");
    let report = {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        write_optimized_copy(pdfium.bindings(), &input, None, &settings(), &output)
    }
    .unwrap();
    assert_eq!(report.image_strips_merged, 4);

    // Test 1-bit CCITT strips merging & passing verify_copy!
    let mut builder = Builder::new();
    for i in 0..4usize {
        let raw = mono_pattern(400, 100);
        let g4 = ccitt::encode_g4(&raw, 400, 100).unwrap();
        let id = builder.add(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 400,
                "Height" => 100,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 1,
                "Filter" => "CCITTFaxDecode",
                "DecodeParms" => dictionary! {
                    "K" => -1,
                    "EndOfBlock" => true,
                    "BlackIs1" => false,
                    "Columns" => 400,
                    "Rows" => 100,
                },
            },
            g4,
        ));
        let key = format!("M{i}");
        builder.xobjects.set(key.as_str(), id);
        let f = 400.0 - (i as f64 + 1.0) * 12.0; // 400 px / (48/72 in) = 600 ppi -> 300 ppi!
        builder
            .content
            .push_str(&format!("q 48 0 0 12 50 {f} cm /{key} Do Q\n"));
    }
    let (mut doc, _) = builder.finish(Dictionary::new());
    let input = write_document(&mut doc, dir.path());
    let output = dir.path().join("merged-ccitt.pdf");
    let report = {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        write_optimized_copy(pdfium.bindings(), &input, None, &settings(), &output)
    }
    .unwrap();
    assert_eq!(report.image_strips_merged, 4);
}

#[test]
fn strip_merge_negative_guards() {
    // 1. Intervening operator (e.g. /P BDC ... EMC or clip) breaks adjacency.
    {
        let mut builder = Builder::new();
        let s0 = builder.add(solid_rgb_flate(400, 100, [200, 20, 20]));
        let s1 = builder.add(solid_rgb_flate(400, 100, [20, 200, 20]));
        builder.xobjects.set("S0", s0);
        builder.xobjects.set("S1", s1);
        builder.content.push_str(
            "q 100 0 0 25 50 375 cm /S0 Do Q\n/Artifact BMC EMC\nq 100 0 0 25 50 350 cm /S1 Do Q\n",
        );
        let (mut doc, _) = builder.finish(Dictionary::new());
        let report = run_optimize(&mut doc, &settings());
        assert_eq!(report.image_strips_merged, 0);
    }

    // 2. Shared XObject (drawn twice, OR referenced by an annotation appearance) NOT merged.
    {
        let mut builder = Builder::new();
        let s0 = builder.add(solid_rgb_flate(400, 100, [200, 20, 20]));
        builder.xobjects.set("S0", s0);
        builder
            .content
            .push_str("q 100 0 0 25 50 375 cm /S0 Do Q\nq 100 0 0 25 50 350 cm /S0 Do Q\n");
        let (mut doc, _) = builder.finish(Dictionary::new());
        let report = run_optimize(&mut doc, &settings());
        assert_eq!(report.image_strips_merged, 0);
    }
    {
        let mut builder = Builder::new();
        let s0 = builder.add(solid_rgb_flate(400, 100, [200, 20, 20]));
        let s1 = builder.add(solid_rgb_flate(400, 100, [20, 200, 20]));
        let appearance = builder.add(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 25.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Im" => s0 } },
            },
            b"q 100 0 0 25 0 0 cm /Im Do Q".to_vec(),
        ));
        let annot = builder.add(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 100.into(), 25.into()],
            "AP" => dictionary! { "N" => appearance },
        });
        builder.xobjects.set("S0", s0);
        builder.xobjects.set("S1", s1);
        builder
            .content
            .push_str("q 100 0 0 25 50 375 cm /S0 Do Q\nq 100 0 0 25 50 350 cm /S1 Do Q\n");
        let (mut doc, _) = builder.finish(dictionary! { "Annots" => vec![annot.into()] });
        let report = run_optimize(&mut doc, &settings());
        assert_eq!(report.image_strips_merged, 0);
    }

    // 3. Mismatched PPI (>1%), mismatched width, mismatched /Interpolate, or /OC NOT merged.
    {
        let mut builder = Builder::new();
        let s0 = builder.add(solid_rgb_flate(400, 100, [200, 20, 20]));
        let s1_ppi = builder.add(solid_rgb_flate(400, 120, [20, 200, 20])); // +20% height in same 25pt
        let mut s2_interp = solid_rgb_flate(400, 100, [20, 20, 200]);
        s2_interp.dict.set("Interpolate", true);
        let s2_interp = builder.add(s2_interp);
        let mut s3_oc = solid_rgb_flate(400, 100, [200, 200, 20]);
        s3_oc
            .dict
            .set("OC", dictionary! { "Type" => "OCG", "Name" => "Layer1" });
        let s3_oc = builder.add(s3_oc);

        builder.xobjects.set("S0", s0);
        builder.xobjects.set("S1", s1_ppi);
        builder.xobjects.set("S2", s2_interp);
        builder.xobjects.set("S3", s3_oc);
        builder.content.push_str(
            "q 100 0 0 25 50 375 cm /S0 Do Q\n\
             q 100 0 0 25 50 350 cm /S1 Do Q\n\
             q 100 0 0 25 50 325 cm /S2 Do Q\n\
             q 100 0 0 25 50 300 cm /S3 Do Q\n",
        );
        let (mut doc, _) = builder.finish(Dictionary::new());
        let report = run_optimize(&mut doc, &settings());
        assert_eq!(report.image_strips_merged, 0);
    }

    // 4. Inline image (BI ... ID ... EI) in content stream skips strip merging on that stream.
    {
        let mut builder = Builder::new();
        let s0 = builder.add(solid_rgb_flate(400, 100, [200, 20, 20]));
        let s1 = builder.add(solid_rgb_flate(400, 100, [20, 200, 20]));
        builder.xobjects.set("S0", s0);
        builder.xobjects.set("S1", s1);
        builder.content.push_str(
            "BI /W 1 /H 1 /CS /G /BPC 8 ID \x7F\nEI\n\
             q 100 0 0 25 50 375 cm /S0 Do Q\nq 100 0 0 25 50 350 cm /S1 Do Q\n",
        );
        let (mut doc, _) = builder.finish(Dictionary::new());
        let report = run_optimize(&mut doc, &settings());
        assert_eq!(report.image_strips_merged, 0);
    }

    // 5. `lossless` preset (!downsample && Retain) MUST NOT bloat JPEG strips into Flate!
    {
        let mut builder = Builder::new();
        for i in 0..4usize {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 70)
                .encode(
                    &noise(200 * 50 * 3, 50 + i as u32),
                    200,
                    50,
                    image::ExtendedColorType::Rgb8,
                )
                .unwrap();
            let id = builder.add(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 200,
                    "Height" => 50,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                    "Filter" => "DCTDecode",
                },
                jpeg,
            ));
            let key = format!("J{i}");
            builder.xobjects.set(key.as_str(), id);
            let f = 400.0 - (i as f64 + 1.0) * 25.0;
            builder
                .content
                .push_str(&format!("q 100 0 0 25 50 {f} cm /{key} Do Q\n"));
        }
        let (mut doc, _) = builder.finish(Dictionary::new());
        let mut lossless_cfg = settings();
        lossless_cfg.color = image_settings(false, ImageCompression::Retain);
        lossless_cfg.gray = image_settings(false, ImageCompression::Retain);
        let report = run_optimize(&mut doc, &lossless_cfg);
        assert_eq!(report.image_strips_merged, 0);
    }

    // 6. Multi-stream `/Contents` carrying a rotated CTM from stream 0 into stream 1 NOT merged.
    {
        let mut builder = Builder::new();
        let s0 = builder.add(solid_rgb_flate(400, 100, [200, 20, 20]));
        let s1 = builder.add(solid_rgb_flate(400, 100, [20, 200, 20]));
        builder.xobjects.set("S0", s0);
        builder.xobjects.set("S1", s1);
        let (mut doc, page) = builder.finish(Dictionary::new());
        let stream0 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 0 1 -1 0 300 0 cm\n".to_vec(),
        ));
        let stream1 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 100 0 0 25 50 375 cm /S0 Do Q\nq 100 0 0 25 50 350 cm /S1 Do Q\nQ\n".to_vec(),
        ));
        if let Object::Dictionary(page_dict) = doc.objects.get_mut(&page).unwrap() {
            page_dict.set("Contents", vec![stream0.into(), stream1.into()]);
        }
        let report = run_optimize(&mut doc, &settings());
        assert_eq!(report.image_strips_merged, 0);
    }

    // 7. Page `/XObject` containing a Form XObject without its own `/Resources` (inheriting page
    //    resources, so it may draw `/S0` or `/S1`) skips strip merging conservatively.
    {
        let mut builder = Builder::new();
        let s0 = builder.add(solid_rgb_flate(400, 100, [200, 20, 20]));
        let s1 = builder.add(solid_rgb_flate(400, 100, [20, 200, 20]));
        let inheriting_form = builder.add(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 25.into()],
            },
            b"q 100 0 0 25 0 0 cm /S0 Do Q".to_vec(),
        ));
        builder.xobjects.set("S0", s0);
        builder.xobjects.set("S1", s1);
        builder.xobjects.set("FmInherit", inheriting_form);
        builder.content.push_str(
            "q 100 0 0 25 50 375 cm /S0 Do Q\nq 100 0 0 25 50 350 cm /S1 Do Q\n/FmInherit Do\n",
        );
        let (mut doc, _) = builder.finish(Dictionary::new());
        let report = run_optimize(&mut doc, &settings());
        assert_eq!(report.image_strips_merged, 0);
    }
}
