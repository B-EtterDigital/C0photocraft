//! The small pictures inside a photo's metadata, and taking them out.
//!
//! A camera writes its photo a second time, small, into the EXIF (IFD1), often a larger one into its
//! maker note, and some software writes one into the XMP (`xmpGImg:image`). An editor that carries
//! the metadata along carries those pictures along: a photo that was cropped or painted over still
//! held the whole original in every file saved from it, and [`crate::export_exif`] only unlinks
//! IFD1. So a document takes a file's metadata through here when it is opened, and no save, export
//! or project written from it has them.
//!
//! Nothing moves, so every offset stays valid: bytes that belong to no directory (an unlinked IFD1
//! among them) and the pictures in the maker note become zeros, the XMP text becomes blanks.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ops::Range;

use crate::orientation::{Order, tiff_body};

const HEADER: usize = 8;
const ENTRY: usize = 12;
const TAG_EXIF: u16 = 0x8769;
const TAG_GPS: u16 = 0x8825;
const TAG_INTEROPERABILITY: u16 = 0xA005;
const TAG_MAKER_NOTE: u16 = 0x927C;
const JPEG_START: &[u8] = &[0xFF, 0xD8, 0xFF];
/// Quantization tables and scan headers as JPEG encoders write them. A maker may store its preview
/// with a changed first byte, and then only these tell that a picture is there.
const JPEG_INSIDE: [&[u8]; 4] = [&[0xFF, 0xDB, 0, 0x43], &[0xFF, 0xDB, 0, 0x84], &[0xFF, 0xDA, 0, 0x0C, 3], &[0xFF, 0xDA, 0, 8, 1]];
const XMP_IMAGE: &str = "GImg:image";

/// `exif` without the small pictures of the photo. A block whose directories can't be read is
/// returned as it is, or as `None` when there is a picture in it.
pub fn exif_without_previews(exif: &[u8]) -> Option<Cow<'_, [u8]>> {
    readable_without_previews(exif).or_else(|| (!holds_picture(exif)).then_some(Cow::Borrowed(exif)))
}

fn readable_without_previews(exif: &[u8]) -> Option<Cow<'_, [u8]>> {
    let body = tiff_body(exif);
    let order = match body.get(..4)? {
        [b'I', b'I', 42, 0] => Order::Little,
        [b'M', b'M', 0, 42] => Order::Big,
        _ => return None,
    };
    let mut walk = Walk { body, order, seen: BTreeSet::new(), used: std::iter::once(0..HEADER).collect(), notes: Vec::new() };
    let next = walk.directory(walk.offset(4)?)?;
    let Walk { mut used, notes, .. } = walk;
    let mut out = body.to_vec();
    clear(&mut out, next);
    used.sort_unstable_by_key(|range| range.start);
    let mut at = 0;
    for range in used {
        clear(&mut out, at..range.start);
        at = at.max(range.end);
    }
    clear(&mut out, at..body.len());
    for note in notes {
        if let Some(note) = out.get_mut(note) {
            clear_maker_note(note);
        }
    }
    if out == body {
        return Some(Cow::Borrowed(exif));
    }
    let mut whole = exif.get(..exif.len().checked_sub(body.len())?)?.to_vec();
    whole.append(&mut out);
    Some(Cow::Owned(whole))
}

/// `xmp` with every `xmpGImg:image` (a JPEG as base64) blank, as an element or as an attribute.
pub fn xmp_without_previews(xmp: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut kept = 0;
    for (found, _) in xmp.match_indices(XMP_IMAGE) {
        let after = found + XMP_IMAGE.len();
        let Some(rest) = xmp.get(after..) else { continue };
        let open = match rest.as_bytes() {
            [b'>', ..] => 1,
            [b'=', b'"' | b'\'', ..] => 2,
            _ => continue,
        };
        let start = after + open;
        let Some(text) = xmp.get(start..) else { continue };
        let end = start + text.find(['<', '"', '\'']).unwrap_or(text.len());
        let picture = xmp.get(start..end).unwrap_or_default();
        if start < kept || picture.trim().is_empty() {
            continue;
        }
        out.push_str(xmp.get(kept..start).unwrap_or_default());
        out.extend(std::iter::repeat_n(' ', picture.len()));
        kept = end;
    }
    if kept == 0 {
        return Cow::Borrowed(xmp);
    }
    out.push_str(xmp.get(kept..).unwrap_or_default());
    Cow::Owned(out)
}

fn clear(bytes: &mut [u8], range: Range<usize>) {
    if let Some(range) = bytes.get_mut(range) {
        range.fill(0);
    }
}

struct Walk<'a> {
    body: &'a [u8],
    order: Order,
    /// Each directory is walked once, so directories that name each other end.
    seen: BTreeSet<usize>,
    /// The bytes the directories and their values stand in.
    used: Vec<Range<usize>>,
    notes: Vec<Range<usize>>,
}

impl Walk<'_> {
    fn offset(&self, at: usize) -> Option<usize> {
        usize::try_from(self.order.u32(self.body, at)?).ok()
    }

    /// Walks the directory at `at` and those it names; returns where its next-IFD pointer stands.
    fn directory(&mut self, at: usize) -> Option<Range<usize>> {
        let entries = at.checked_add(2)?;
        let count = usize::from(self.order.u16(self.body, at)?);
        let next = entries.checked_add(count.checked_mul(ENTRY)?)?;
        let end = next.checked_add(4)?;
        if at < HEADER || count == 0 || end > self.body.len() || !self.seen.insert(at) {
            return None;
        }
        self.used.push(at..end);
        for entry in (entries..next).step_by(ENTRY) {
            // An entry that points outside the block has nothing in it.
            let _ = self.entry(entry);
        }
        Some(next..end)
    }

    fn entry(&mut self, at: usize) -> Option<()> {
        let count = usize::try_from(self.order.u32(self.body, at + 4)?).ok()?;
        let size = type_bytes(self.order.u16(self.body, at + 2)?).checked_mul(count)?;
        let start = if size > 4 { self.offset(at + 8)? } else { at + 8 };
        let value = start..start.checked_add(size)?;
        if value.end > self.body.len() {
            return None;
        }
        self.used.push(value.clone());
        match self.order.u16(self.body, at)? {
            TAG_EXIF | TAG_GPS | TAG_INTEROPERABILITY => self.directory(self.offset(at + 8)?).map(|_| ()),
            TAG_MAKER_NOTE => {
                self.notes.push(value);
                Some(())
            }
            _ => Some(()),
        }
    }
}

/// Bytes per value of a TIFF field type, 0 for one TIFF doesn't define.
fn type_bytes(ty: u16) -> usize {
    match ty {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => 0,
    }
}

/// Clears every JPEG in a maker note. When a picture is left in it after that, the whole note goes:
/// makers lay it out as they like.
fn clear_maker_note(note: &mut [u8]) {
    let mut from = 0;
    while let Some(start) = find(note, JPEG_START, from) {
        let end = jpeg_end(note, start);
        clear(note, start..end);
        from = end;
    }
    if holds_picture(note) {
        note.fill(0);
    }
}

fn holds_picture(bytes: &[u8]) -> bool {
    JPEG_INSIDE.iter().any(|inside| find(bytes, inside, 0).is_some())
}

fn find(bytes: &[u8], what: &[u8], from: usize) -> Option<usize> {
    let found = bytes.get(from..)?.windows(what.len()).position(|window| window == what)?;
    Some(from + found)
}

/// Where the JPEG at `start` ends. Its segments are skipped, so a picture inside its own metadata
/// doesn't end it; one that is cut off ends with the note.
fn jpeg_end(bytes: &[u8], start: usize) -> usize {
    let mut at = start + 2;
    while let Some([0xFF, marker, high, low]) = bytes.get(at..at + 4) {
        if *marker == 0xD9 {
            return at + 2;
        }
        at += 2 + usize::from(u16::from_be_bytes([*high, *low])).max(2);
        if *marker == 0xDA {
            break;
        }
    }
    find(bytes, &[0xFF, 0xD9], at).map_or(bytes.len(), |end| end + 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG whose own metadata holds an end marker, with `fill` as its picture data.
    fn jpeg(fill: u8) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0xFF, 0xD9, 0xFF, 0xDB, 0, 0x43];
        out.extend([1; 65]);
        out.extend([0xFF, 0xDA, 0, 0x0C, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0]);
        out.extend([fill; 40]);
        out.extend([0xFF, 0xD9]);
        out
    }

    /// IFD0 with a maker's name and the EXIF directory, which has a maker note; then IFD1's picture.
    /// `linked` says whether IFD0 names IFD1.
    fn camera(little: bool, note: &[u8], thumbnail: &[u8], linked: bool) -> Vec<u8> {
        let u16 = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let u32 = |v: usize| if little { (v as u32).to_le_bytes() } else { (v as u32).to_be_bytes() };
        let entry = |tag: u16, ty: u16, count: usize, value: usize| [u16(tag).to_vec(), u16(ty).to_vec(), u32(count).to_vec(), u32(value).to_vec()].concat();
        let (make, exif, note_at) = (38, 44, 62);
        let ifd1 = note_at + note.len();
        [
            b"Exif\0\0".to_vec(),
            if little { b"II*\0".to_vec() } else { b"MM\0*".to_vec() },
            u32(8).to_vec(),
            u16(2).to_vec(),
            entry(0x010F, 2, 6, make),
            entry(TAG_EXIF, 4, 1, exif),
            u32(if linked { ifd1 } else { 0 }).to_vec(),
            b"NIKON\0".to_vec(),
            u16(1).to_vec(),
            entry(TAG_MAKER_NOTE, 7, note.len(), note_at),
            u32(0).to_vec(),
            note.to_vec(),
            u16(1).to_vec(),
            entry(0x0201, 4, 1, ifd1 + 18),
            u32(0).to_vec(),
            thumbnail.to_vec(),
        ]
        .concat()
    }

    fn holds(bytes: &[u8], fill: u8) -> bool {
        find(bytes, &[fill; 8], 0).is_some()
    }

    #[test]
    fn a_photos_exif_loses_its_small_pictures_and_keeps_the_rest_in_place() {
        for little in [true, false] {
            for linked in [true, false] {
                let note = [b"Nikon\0".to_vec(), jpeg(0xA5), b"lens".to_vec()].concat();
                let exif = camera(little, &note, &jpeg(0x5A), linked);
                assert!(holds(&exif, 0xA5) && holds(&exif, 0x5A));
                let out = exif_without_previews(&exif).unwrap();
                assert!(!holds(&out, 0xA5) && !holds(&out, 0x5A), "linked {linked}");
                assert_eq!(find(&out, JPEG_START, 0), None);
                assert_eq!(out.len(), exif.len());
                for kept in [&b"NIKON"[..], b"Nikon", b"lens"] {
                    assert_eq!(find(&out, kept, 0), find(&exif, kept, 0));
                }
                assert!(matches!(exif_without_previews(&out), Some(Cow::Borrowed(_))), "done once");
            }
        }
    }

    #[test]
    fn a_maker_note_with_a_picture_that_starts_differently_goes_as_a_whole() {
        let mut hidden = jpeg(0xA5);
        hidden[0] = 2;
        let out = exif_without_previews(&camera(true, &[b"Minolta".to_vec(), hidden].concat(), &[], false)).unwrap().into_owned();
        assert!(!holds(&out, 0xA5) && find(&out, b"Minolta", 0).is_none());
        assert!(find(&out, b"NIKON", 0).is_some());
    }

    #[test]
    fn unreadable_exif_stays_unless_a_picture_is_in_it_and_directories_that_name_each_other_end() {
        for bad in [&b""[..], b"Exif\0\0", b"II*\0", b"Exif\0\0II*\0\x08\0\0\0\xFF\xFF", b"no directory here, only text"] {
            assert_eq!(exif_without_previews(bad).as_deref(), Some(bad));
            assert_eq!(exif_without_previews(&[bad, &jpeg(0xA5)].concat()), None);
        }
        // Every entry of the directory at 8 names the directory at 8.
        let count = 5_000_u16;
        let mut exif = [&b"II*\0"[..], &8_u32.to_le_bytes(), &count.to_le_bytes()].concat();
        for _ in 0..count {
            exif.extend([&TAG_EXIF.to_le_bytes()[..], &4_u16.to_le_bytes(), &1_u32.to_le_bytes(), &8_u32.to_le_bytes()].concat());
        }
        exif.extend([0; 4]);
        assert!(matches!(exif_without_previews(&exif), Some(Cow::Borrowed(_))));
    }

    #[test]
    fn xmp_loses_its_small_picture_as_an_element_and_as_an_attribute() {
        let xmp = "<a xmpGImg:image='/9j/4AAQ' b='1'><xmpGImg:width>64</xmpGImg:width><xmpGImg:image>/9j/ü&#xA;4AAQ</xmpGImg:image></a>";
        let out = xmp_without_previews(xmp);
        assert!(!out.contains("/9j/") && !out.contains("4AAQ"));
        assert_eq!(out.len(), xmp.len());
        assert!(out.starts_with("<a xmpGImg:image='        ' b='1'><xmpGImg:width>64</xmpGImg:width><xmpGImg:image> "));
        assert!(out.ends_with(" </xmpGImg:image></a>"));
        assert!(matches!(xmp_without_previews(&out), Cow::Borrowed(_)), "done once");
        assert!(matches!(xmp_without_previews("<a/>"), Cow::Borrowed(_)));
    }
}
