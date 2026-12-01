//! Photo details (Settings → Privacy): photos can carry where and when they were
//! taken and which phone took them. Unless the person chose to keep them, they are
//! removed on this device just before a file is encrypted and uploaded, from JPEG
//! and HEIC files, whatever their name. A JPEG keeps only its orientation, so it
//! still shows upright; HEIC keeps its own rotation outside these details.

use std::sync::atomic::{AtomicBool, Ordering};

/// The person chose "Keep" (see `audio::Settings::keep_photo_details`).
static KEEP: AtomicBool = AtomicBool::new(false);

/// Follow the setting; called when settings load or change.
pub fn keep(on: bool) {
    KEEP.store(on, Ordering::Relaxed);
}

/// A file about to be uploaded, without its photo details unless they are kept.
/// Anything else, or a photo this can't read, goes as it is.
pub fn prepare(bytes: Vec<u8>) -> Vec<u8> {
    match KEEP.load(Ordering::Relaxed) {
        true => bytes,
        false => strip(bytes),
    }
}

/// A photo without its details; anything else as it is.
fn strip(mut bytes: Vec<u8>) -> Vec<u8> {
    if let Some(stripped) = strip_jpeg(&bytes) {
        return stripped;
    }
    if is_heif(&bytes) && !strip_heif(&mut bytes) {
        tracing::warn!("removing photo details from a HEIC file failed");
    }
    bytes
}

/// A JPEG with only its pictures, colour profile and orientation: EXIF (location,
/// time, camera), XMP, IPTC, comments and anything after the picture (such as a
/// motion photo's video) are left out. `None` when it isn't a JPEG this can read.
fn strip_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..2]);
    let mut orientation = None;
    // Where the orientation goes: where the EXIF was.
    let mut exif_at = None;
    let mut at = 2;
    loop {
        // Markers may be padded with extra 0xFF bytes.
        while data.get(at) == Some(&0xFF) && data.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        if *data.get(at)? != 0xFF {
            return None;
        }
        let marker = *data.get(at + 1)?;
        match marker {
            // End of the picture: drop whatever follows.
            0xD9 => {
                out.extend_from_slice(&[0xFF, 0xD9]);
                break;
            }
            0x01 | 0xD0..=0xD7 => {
                out.extend_from_slice(&data[at..at + 2]);
                at += 2;
                continue;
            }
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([*data.get(at + 2)?, *data.get(at + 3)?]));
        let end = at + 2 + length;
        let segment = data.get(at..end)?;
        let body = &segment[4.min(segment.len())..];
        let keep = match marker {
            // JFIF, and the colour profile.
            0xE0 => true,
            0xE2 => body.starts_with(b"ICC_PROFILE\0"),
            // Adobe's colour transform, needed to show some JPEGs right.
            0xEE => body.starts_with(b"Adobe"),
            0xE1 => {
                if let Some(tiff) = body.strip_prefix(b"Exif\0\0") {
                    orientation =
                        orientation.or(image::metadata::Orientation::from_exif_chunk(tiff));
                    exif_at.get_or_insert(out.len());
                }
                false
            }
            // Other app data (XMP, IPTC, makers' own) and comments.
            0xE3..=0xED | 0xEF | 0xFE => false,
            _ => true,
        };
        if keep {
            out.extend_from_slice(segment);
        }
        at = end;
        if marker == 0xDA {
            // The picture's data, up to the next marker.
            let start = at;
            while at + 1 < data.len()
                && !(data[at] == 0xFF && !matches!(data[at + 1], 0x00 | 0xD0..=0xD7 | 0xFF))
            {
                at += 1;
            }
            if at + 1 >= data.len() {
                // Cut short: keep what there is.
                out.extend_from_slice(&data[start..]);
                break;
            }
            out.extend_from_slice(&data[start..at]);
        }
    }
    if let (Some(orientation), Some(exif_at)) = (orientation, exif_at)
        && orientation != image::metadata::Orientation::NoTransforms
    {
        out.splice(exif_at..exif_at, orientation_exif(orientation.to_exif()));
    }
    Some(out)
}

/// An EXIF segment holding only the orientation.
fn orientation_exif(value: u8) -> Vec<u8> {
    let mut segment = vec![0xFF, 0xE1, 0, 34];
    segment.extend_from_slice(b"Exif\0\0");
    // Big-endian TIFF header, one entry: Orientation (0x0112), SHORT, 1; no next IFD.
    segment.extend_from_slice(b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0");
    segment.extend_from_slice(&[value, 0, 0, 0, 0, 0, 0]);
    segment
}

/// HEIC, HEIF and AVIF are boxes (ISO BMFF) starting with `ftyp`.
fn is_heif(data: &[u8]) -> bool {
    data.get(4..8) == Some(b"ftyp")
        && data.get(8..12).is_some_and(|brand| {
            [
                b"heic", b"heix", b"heim", b"heis", b"mif1", b"msf1", b"avif",
            ]
            .iter()
            .any(|known| brand == *known)
        })
}

/// Blank the EXIF and XMP items of a HEIF in place, so nothing else moves: EXIF
/// becomes an empty one and XMP spaces. Rotation is kept in its own boxes.
/// False when the file couldn't be read.
fn strip_heif(data: &mut [u8]) -> bool {
    let Some(meta) = boxes(data, 0, data.len()).find(|(kind, _)| kind == b"meta") else {
        // No metadata box: nothing to remove.
        return true;
    };
    // `meta` is a full box: version and flags come first.
    let children = boxes(data, meta.1.start + 4, meta.1.end).collect::<Vec<_>>();
    let (Some(iinf), Some(iloc)) = (
        children.iter().find(|(kind, _)| kind == b"iinf"),
        children.iter().find(|(kind, _)| kind == b"iloc"),
    ) else {
        return true;
    };
    let Some(details) = detail_items(data, iinf.1.clone()) else {
        return false;
    };
    if details.is_empty() {
        return true;
    }
    let Some(extents) = item_extents(data, iloc.1.clone(), &details) else {
        return false;
    };
    for (exif, range) in extents {
        let Some(bytes) = data.get_mut(range) else {
            return false;
        };
        if exif {
            bytes.fill(0);
            // The offset to the TIFF header (0), then an empty big-endian TIFF.
            let empty = b"\0\0\0\0MM\0\x2a\0\0\0\x08\0\0\0\0\0\0";
            if bytes.len() >= empty.len() {
                bytes[..empty.len()].copy_from_slice(empty);
            }
        } else {
            bytes.fill(b' ');
        }
    }
    true
}

/// Child boxes in `data[at..end]`: type and contents.
fn boxes(
    data: &[u8],
    mut at: usize,
    end: usize,
) -> impl Iterator<Item = ([u8; 4], std::ops::Range<usize>)> + '_ {
    std::iter::from_fn(move || {
        let size = number(data, at, 4)? as usize;
        let kind: [u8; 4] = data.get(at + 4..at + 8)?.try_into().ok()?;
        let (header, size) = match size {
            0 => (8, end - at),
            1 => (16, number(data, at + 8, 8)? as usize),
            size => (8, size),
        };
        let next = at
            .checked_add(size)
            .filter(|&next| next <= end && size >= header)?;
        let range = at + header..next;
        at = next;
        Some((kind, range))
    })
}

/// A big-endian number of `bytes` bytes at `at`.
fn number(data: &[u8], at: usize, bytes: usize) -> Option<u64> {
    let field = data.get(at..at.checked_add(bytes)?)?;
    Some(
        field
            .iter()
            .fold(0, |sum, byte| (sum << 8) | u64::from(*byte)),
    )
}

/// The items in `iinf` holding photo details: their ID, and whether it is EXIF
/// (else XMP).
fn detail_items(data: &[u8], iinf: std::ops::Range<usize>) -> Option<Vec<(u32, bool)>> {
    let count_size = if *data.get(iinf.start)? == 0 { 2 } else { 4 };
    let mut found = Vec::new();
    for (kind, infe) in boxes(data, iinf.start + 4 + count_size, iinf.end) {
        let version = *data.get(infe.start)?;
        if kind != *b"infe" || version < 2 {
            continue;
        }
        let id_size = if version == 2 { 2 } else { 4 };
        let id = number(data, infe.start + 4, id_size)? as u32;
        let item_type = data.get(infe.start + 6 + id_size..infe.start + 10 + id_size)?;
        if item_type == b"Exif" {
            found.push((id, true));
        } else if item_type == b"mime" {
            // The item's name, then its content type.
            let rest = data.get(infe.start + 10 + id_size..infe.end)?;
            let content_type = rest.split(|&byte| byte == 0).nth(1).unwrap_or_default();
            if content_type.windows(3).any(|part| part == b"xml") {
                found.push((id, false));
            }
        }
    }
    Some(found)
}

/// Where in the file the `items` are (from `iloc`), with whether each is EXIF.
fn item_extents(
    data: &[u8],
    iloc: std::ops::Range<usize>,
    items: &[(u32, bool)],
) -> Option<Vec<(bool, std::ops::Range<usize>)>> {
    let version = *data.get(iloc.start)?;
    let mut at = iloc.start + 4;
    let sizes = number(data, at, 2)? as usize;
    let (offset_size, length_size) = ((sizes >> 12) & 15, (sizes >> 8) & 15);
    let (base_size, index_size) = ((sizes >> 4) & 15, if version > 0 { sizes & 15 } else { 0 });
    at += 2;
    let wide = if version < 2 { 2 } else { 4 };
    let count = number(data, at, wide)?;
    at += wide;
    let mut found = Vec::new();
    for _ in 0..count {
        let id = number(data, at, wide)? as u32;
        at += wide;
        let mut method = 0;
        if version > 0 {
            method = number(data, at, 2)? & 15;
            at += 2;
        }
        // The data reference index.
        at += 2;
        let base = number(data, at, base_size)?;
        at += base_size;
        let extents = number(data, at, 2)?;
        at += 2;
        let wanted = items.iter().find(|(item, _)| *item == id);
        for _ in 0..extents {
            at += index_size;
            let offset = number(data, at, offset_size)?;
            at += offset_size;
            let length = number(data, at, length_size)?;
            at += length_size;
            if let Some((_, exif)) = wanted {
                // Only data in the file itself; length 0 runs to the end.
                if method != 0 {
                    return None;
                }
                let start = usize::try_from(base.checked_add(offset)?).ok()?;
                let end = match length {
                    0 => data.len(),
                    length => start.checked_add(usize::try_from(length).ok()?)?,
                };
                found.push((*exif, start..end));
            }
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageDecoder as _, ImageEncoder as _};

    /// Bytes that stand for a GPS position in the test photos.
    const PLACE: &[u8] = b"52N-4E-somewhere";

    /// Little-endian EXIF with an orientation, a GPS IFD holding `PLACE`, and the
    /// camera's make.
    fn exif(orientation: u16) -> Vec<u8> {
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        // IFD0 at 8: three entries.
        tiff.extend_from_slice(&3u16.to_le_bytes());
        // Make (0x010F), ASCII, 8 bytes at 50.
        tiff.extend_from_slice(&[0x0F, 0x01, 2, 0, 8, 0, 0, 0, 50, 0, 0, 0]);
        // Orientation (0x0112), SHORT, 1.
        tiff.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0]);
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&[0, 0]);
        // GPS IFD pointer (0x8825), LONG, at 58.
        tiff.extend_from_slice(&[0x25, 0x88, 4, 0, 1, 0, 0, 0, 58, 0, 0, 0]);
        tiff.extend_from_slice(&[0; 4]);
        assert_eq!(tiff.len(), 50);
        tiff.extend_from_slice(b"Phone7\0\0");
        // GPS IFD at 58: one entry, GPSLatitude-ish bytes at 76.
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&[2, 0, 7, 0, 16, 0, 0, 0, 76, 0, 0, 0]);
        tiff.extend_from_slice(&[0; 4]);
        tiff.extend_from_slice(PLACE);
        tiff
    }

    fn photo(orientation: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
        encoder.set_exif_metadata(exif(orientation)).unwrap();
        let pixels = image::RgbImage::from_pixel(8, 4, image::Rgb([200, 30, 30]));
        encoder
            .write_image(pixels.as_raw(), 8, 4, image::ExtendedColorType::Rgb8)
            .unwrap();
        // A motion photo's video, or a maker's trailer, after the picture.
        bytes.extend_from_slice(PLACE);
        bytes
    }

    fn contains(bytes: &[u8], part: &[u8]) -> bool {
        bytes.windows(part.len()).any(|window| window == part)
    }

    fn orientation(bytes: &[u8]) -> image::metadata::Orientation {
        let mut decoder =
            image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(bytes)).unwrap();
        decoder.orientation().unwrap()
    }

    #[test]
    fn jpeg_loses_its_location_and_camera_but_stays_upright() {
        let original = photo(6);
        assert!(contains(&original, PLACE) && contains(&original, b"Phone7"));
        let stripped = strip_jpeg(&original).unwrap();
        assert!(!contains(&stripped, PLACE), "the location is gone");
        assert!(!contains(&stripped, b"Phone7"), "the camera is gone");
        assert!(stripped.ends_with(&[0xFF, 0xD9]));
        assert_eq!(
            orientation(&stripped),
            image::metadata::Orientation::Rotate90
        );
        let picture = image::load_from_memory(&stripped).unwrap();
        assert_eq!((picture.width(), picture.height()), (8, 4));
        // Upright already: no EXIF at all.
        let upright = strip_jpeg(&photo(1)).unwrap();
        assert!(!contains(&upright, b"Exif"));
    }

    #[test]
    fn only_photos_change() {
        assert!(!contains(&strip(photo(6)), PLACE));
        assert_eq!(strip(b"hello".to_vec()), b"hello");
        let png = b"\x89PNG\r\n\x1a\n52N-4E-somewhere".to_vec();
        assert_eq!(strip(png.clone()), png);
    }

    #[test]
    fn heic_loses_its_location_in_place() {
        let exif_item = [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif(6)].concat();
        let xmp = b"<x:xmpmeta>52N-4E</x:xmpmeta>";
        // ftyp, then meta (iinf with an Exif and an XMP item, iloc), then mdat.
        let full = |kind: &[u8], body: &[u8]| {
            [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
        };
        let infe = |id: u8, kind: &[u8], rest: &[u8]| {
            full(
                b"infe",
                &[&[2, 0, 0, 0, 0, id, 0, 0][..], kind, rest].concat(),
            )
        };
        let iinf = full(
            b"iinf",
            &[
                &[0u8, 0, 0, 0, 0, 2][..],
                &infe(1, b"Exif", b"\0"),
                &infe(2, b"mime", b"\0application/rdf+xml\0"),
            ]
            .concat(),
        );
        let ftyp = full(b"ftyp", b"heic\0\0\0\0mif1heic");
        let iloc_size = 8 + 4 + 2 + 2 + 2 * (2 + 2 + 2 + 4 + 4);
        let meta_size = 8 + 4 + iinf.len() + iloc_size;
        let mdat_at = ftyp.len() + meta_size + 8;
        let location = |id: u8, at: usize, length: usize| {
            [
                &[0, id, 0, 0, 0, 1][..],
                &(at as u32).to_be_bytes(),
                &(length as u32).to_be_bytes(),
            ]
            .concat()
        };
        let iloc = full(
            b"iloc",
            &[
                &[0u8, 0, 0, 0, 0x44, 0x00, 0, 2][..],
                &location(1, mdat_at, exif_item.len()),
                &location(2, mdat_at + exif_item.len(), xmp.len()),
            ]
            .concat(),
        );
        assert_eq!(iloc.len(), iloc_size);
        let meta = full(b"meta", &[&[0u8; 4][..], &iinf, &iloc].concat());
        let mdat = full(b"mdat", &[&exif_item[..], xmp].concat());
        let original = [ftyp, meta, mdat].concat();
        assert!(is_heif(&original) && contains(&original, PLACE));
        let mut stripped = original.clone();
        assert!(strip_heif(&mut stripped));
        assert_eq!(stripped.len(), original.len());
        assert!(!contains(&stripped, PLACE) && !contains(&stripped, b"52N-4E"));
        assert!(!contains(&stripped, b"Phone7"));
        assert_eq!(
            stripped[..mdat_at],
            original[..mdat_at],
            "nothing else moved"
        );
    }
}
