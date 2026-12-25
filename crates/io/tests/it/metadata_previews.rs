//! A camera's small pictures of its photo (in the maker note and the XMP) don't enter the document,
//! so no file saved from a cropped or painted photo shows the photo as it was.

use std::sync::Arc;

use photocraft_codecs::{ChannelLayout, EncodeOptions, Format, Image, Metadata, SampleType};
use photocraft_doc::Document;
use photocraft_io::*;

const PICTURE: [u8; 8] = [0xA5; 8];
const TEXT: &str = "/9j/4AAQSkZJRg";

/// EXIF with a camera's name and a maker note that holds a JPEG.
fn camera_exif() -> Vec<u8> {
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xDA, 0, 0x0C, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0];
    jpeg.extend([0xA5; 40]);
    jpeg.extend([0xFF, 0xD9]);
    let (make, exif) = (38_u32, 44_u32);
    let note = exif + 18;
    let mut v = [&b"II*\0"[..], &8_u32.to_le_bytes(), &2_u16.to_le_bytes()].concat();
    let entry = |v: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        v.extend([&tag.to_le_bytes()[..], &ty.to_le_bytes(), &count.to_le_bytes(), &value.to_le_bytes()].concat());
    };
    entry(&mut v, 0x010F, 2, 6, make);
    entry(&mut v, 0x8769, 4, 1, exif);
    v.extend([&0_u32.to_le_bytes()[..], b"NIKON\0", &1_u16.to_le_bytes()].concat());
    entry(&mut v, 0x927C, 7, jpeg.len() as u32, note);
    v.extend(0_u32.to_le_bytes());
    v.extend(jpeg);
    v
}

fn xmp() -> String {
    format!(
        "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><rdf:Description \
         xmlns:xmpGImg='http://ns.adobe.com/xap/1.0/g/img/'><xmpGImg:image>{TEXT}</xmpGImg:image></rdf:Description></rdf:RDF></x:xmpmeta>"
    )
}

fn holds(bytes: &[u8], what: &[u8]) -> bool {
    bytes.windows(what.len()).any(|window| window == what)
}

fn assert_clean(doc: &Document, from: &str) {
    let exif = doc.metadata.exif.as_deref().expect("the camera data stays");
    assert!(holds(exif, b"NIKON"), "{from}: the camera's name stays");
    assert!(!holds(exif, &PICTURE), "{from}: the picture in the maker note is gone");
    let xmp = doc.metadata.xmp.as_deref().expect("the XMP stays");
    assert!(xmp.contains("xmpGImg:image") && !xmp.contains(TEXT), "{from}: the picture in the XMP is gone");
}

#[test]
fn an_opened_photo_holds_no_small_picture_of_itself_and_saves_none() {
    let meta = Metadata { exif: Some(camera_exif()), xmp: Some(xmp()), ..Default::default() };
    let img = Image::from_raw(6, 4, ChannelLayout::Rgb, SampleType::U8, vec![50; 72]).unwrap().with_meta(meta);
    for (name, format) in [("a.jpg", Format::Jpeg), ("a.png", Format::Png), ("a.webp", Format::WebP), ("a.tif", Format::Tiff)] {
        let file = photocraft_codecs::encode(&img, format, &EncodeOptions::default()).unwrap();
        assert!(holds(&file, &PICTURE) && holds(&file, TEXT.as_bytes()), "{name} holds them, as a camera's file does");
        let doc = import(name, &file).unwrap().document;
        assert_clean(&doc, name);
        for out in ["b.jpg", "b.png", "b.webp", "b.tif", "b.psd"] {
            let saved = export(&doc, out, &ExportOptions::default()).unwrap().bytes;
            assert!(!holds(&saved, &PICTURE) && !holds(&saved, TEXT.as_bytes()), "{name} saved as {out}");
        }
    }
}

#[test]
fn a_psd_or_project_saved_with_them_opens_without_them() {
    let img = Image::from_raw(6, 4, ChannelLayout::Rgb, SampleType::U8, vec![50; 72]).unwrap();
    let mut doc = import("a.png", &photocraft_codecs::encode(&img, Format::Png, &EncodeOptions::default()).unwrap()).unwrap().document;
    doc.metadata.exif = Some(Arc::new(camera_exif()));
    doc.metadata.xmp = Some(xmp().into());
    for name in ["old.psd", "old.pcraft"] {
        let saved = export(&doc, name, &ExportOptions::default()).unwrap().bytes;
        assert_clean(&import(name, &saved).unwrap().document, name);
    }
}
