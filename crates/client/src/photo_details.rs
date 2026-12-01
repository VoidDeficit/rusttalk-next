//! Photo details (Settings → Privacy): photos can carry where and when they were
//! taken and which phone took them. Unless the person chose to keep them, they are
//! removed on this device before a file is encrypted and uploaded, or offered live,
//! from JPEG and HEIC files, whatever their name. A JPEG keeps only its orientation,
//! so it still shows upright; HEIC keeps its own rotation outside these details.
//! A photo whose details can't be removed safely isn't sent (`Unremovable`).

use std::{
    fs,
    io::Read as _,
    ops::Range,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

use image::metadata::Orientation;

/// The person chose "Keep" (see `audio::Settings::keep_photo_details`).
static KEEP: AtomicBool = AtomicBool::new(false);

/// Follow the setting; called when settings load or change.
pub fn keep(on: bool) {
    KEEP.store(on, Ordering::Relaxed);
}

/// A photo whose details couldn't be removed, by file name; it isn't sent.
#[derive(Debug)]
pub struct Unremovable(pub String);

impl std::fmt::Display for Unremovable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&t!("files.photo_details_failed", name = self.0))
    }
}

impl std::error::Error for Unremovable {}

/// A file about to be uploaded, without its photo details unless they are kept.
/// Anything that isn't a photo goes as it is.
pub fn prepare(bytes: Vec<u8>, name: &str) -> Result<Vec<u8>, Unremovable> {
    if KEEP.load(Ordering::Relaxed) {
        return Ok(bytes);
    }
    strip(bytes).ok_or_else(|| {
        tracing::warn!("a photo's details couldn't be removed; not sending it");
        Unremovable(name.to_owned())
    })
}

/// The file to offer live: unless details are kept, a photo's stripped copy in a
/// temporary folder of its own, under the same name, so the offered size matches.
pub fn live_copy(path: PathBuf, name: &str) -> Result<PathBuf, Unremovable> {
    if KEEP.load(Ordering::Relaxed) {
        return Ok(path);
    }
    stripped_copy(path, name)
}

fn stripped_copy(path: PathBuf, name: &str) -> Result<PathBuf, Unremovable> {
    let mut start = Vec::new();
    // Unreadable: the offer fails on its own, as before.
    let Ok(file) = fs::File::open(&path) else {
        return Ok(path);
    };
    if file.take(4096).read_to_end(&mut start).is_err() || !is_photo(&start) {
        return Ok(path);
    }
    let failed = || Unremovable(name.to_owned());
    let bytes = fs::read(&path).map_err(|_| failed())?;
    let stripped = strip(bytes).ok_or_else(failed)?;
    let own = path
        .file_name()
        .map(|own| own.to_string_lossy().into_owned());
    crate::files::keep_written(own.as_deref().unwrap_or("photo"), &stripped).map_err(|error| {
        tracing::warn!(%error, "saving a photo without its details failed");
        failed()
    })
}

fn is_photo(start: &[u8]) -> bool {
    start.starts_with(&[0xFF, 0xD8]) || is_heif(start)
}

/// A photo without its details, anything else as it is; `None` for a photo whose
/// details couldn't be removed.
fn strip(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        strip_jpeg(&bytes)
    } else if is_heif(&bytes) {
        strip_heif(&mut bytes).then_some(bytes)
    } else {
        Some(bytes)
    }
}

/// A JPEG with only its first picture, colour profile and orientation: EXIF
/// (location, time, camera), XMP, IPTC, comments, thumbnails and anything after the
/// picture (a motion photo's video, an HDR gain map or a stereo pair, with the MPF
/// index pointing at them) are left out. `None` when it can't be read.
fn strip_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..2]);
    let (mut exif_orientation, mut xmp_orientation) = (None, None);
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
        if length < 2 {
            return None;
        }
        let end = at + 2 + length;
        let segment = data.get(at..end)?;
        let body = &segment[4..];
        match marker {
            // JFIF without its thumbnail; JFXX (thumbnails only) and others go.
            0xE0 => {
                if body.len() >= 14 && body.starts_with(b"JFIF\0") {
                    out.extend_from_slice(&[0xFF, 0xE0, 0, 16]);
                    out.extend_from_slice(&body[..12]);
                    out.extend_from_slice(&[0, 0]);
                }
            }
            0xE1 => {
                if let Some(tiff) = body.strip_prefix(b"Exif\0\0") {
                    exif_orientation = exif_orientation.or(Orientation::from_exif_chunk(tiff));
                } else if body.starts_with(b"http://ns.adobe.com/xap/1.0/\0") {
                    xmp_orientation = xmp_orientation.or(orientation_in_xmp(body));
                }
            }
            // The colour profile, and Adobe's colour transform, needed to show some
            // JPEGs right.
            0xE2 if body.starts_with(b"ICC_PROFILE\0") => out.extend_from_slice(segment),
            0xEE if body.starts_with(b"Adobe") => out.extend_from_slice(segment),
            // Other app data (XMP, IPTC, MPF, makers' own) and comments.
            0xE2..=0xEF | 0xFE => {}
            _ => out.extend_from_slice(segment),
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
    if let Some(orientation) = exif_orientation.or(xmp_orientation)
        && orientation != Orientation::NoTransforms
    {
        // Right after SOI, or after JFIF, which comes first.
        let place = if out.get(2..4) == Some(&[0xFF, 0xE0]) {
            20
        } else {
            2
        };
        out.splice(place..place, orientation_exif(orientation.to_exif()));
    }
    Some(out)
}

/// `tiff:Orientation` in an XMP packet, as attribute or element.
fn orientation_in_xmp(xmp: &[u8]) -> Option<Orientation> {
    let tag = b"tiff:Orientation";
    let at = xmp.windows(tag.len()).position(|window| window == tag)? + tag.len();
    let value = xmp[at..].iter().take(8).find(|byte| {
        !matches!(
            byte,
            b'=' | b'"' | b'\'' | b'>' | b' ' | b'\t' | b'\r' | b'\n'
        )
    })?;
    Orientation::from_exif(value.checked_sub(b'0')?)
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

/// HEIC, HEIF and AVIF are boxes (ISO BMFF) starting with `ftyp`, naming one of
/// their brands as the main or a compatible one.
fn is_heif(data: &[u8]) -> bool {
    const BRANDS: [&[u8; 4]; 13] = [
        b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"hevm", b"hevs", b"mif1", b"mif2",
        b"msf1", b"avif", b"avis",
    ];
    if data.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let size = number(data, 0, 4).unwrap_or(0) as usize;
    let Some(body) = data.get(8..size.clamp(8, data.len())) else {
        return false;
    };
    // The main brand, the minor version, then compatible brands.
    let (brands, _) = body.as_chunks::<4>();
    let main = brands.iter().take(1);
    main.chain(brands.iter().skip(2))
        .any(|brand| BRANDS.contains(&brand))
}

/// Extents read from `iloc` at most, so a broken file can't make this work forever.
const MAX_EXTENTS: usize = 1 << 16;

/// Blank the EXIF and XMP items of a HEIF in place, so nothing else moves: EXIF
/// becomes an empty one and XMP spaces. Rotation is kept in its own boxes.
/// Everything is checked before the first write: false, with nothing changed, when
/// the details can't be told apart from the rest of the file.
fn strip_heif(data: &mut [u8]) -> bool {
    match detail_ranges(data) {
        Some(ranges) => {
            for (exif, range) in ranges {
                let bytes = &mut data[range];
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
        None => false,
    }
}

/// Where a HEIF's EXIF (`true`) and XMP items are, each checked to lie inside
/// `mdat` or `idat` and apart from every other item's data.
fn detail_ranges(data: &[u8]) -> Option<Vec<(bool, Range<usize>)>> {
    let top = boxes(data, 0..data.len())?;
    let mut metas = top.iter().filter(|(kind, _)| kind == b"meta");
    let Some((_, meta)) = metas.next() else {
        // No items, so no details.
        return Some(Vec::new());
    };
    if metas.next().is_some() || meta.len() < 4 {
        return None;
    }
    // `meta` is a full box: version and flags come first.
    let children = boxes(data, meta.start + 4..meta.end)?;
    let child = |name: &[u8; 4]| {
        let mut found = children.iter().filter(|(kind, _)| kind == name);
        match (found.next(), found.next()) {
            (one, None) => Some(one.map(|(_, span)| span.clone())),
            _ => None,
        }
    };
    let (iinf, iloc, idat) = (child(b"iinf")?, child(b"iloc")?, child(b"idat")?);
    let Some(iinf) = iinf else {
        return Some(Vec::new());
    };
    let details = detail_items(data, iinf)?;
    if details.is_empty() {
        return Some(Vec::new());
    }
    let locations = item_locations(data, iloc?)?;
    let mdats: Vec<_> = (top.iter())
        .filter(|(kind, _)| kind == b"mdat")
        .map(|(_, span)| span.clone())
        .collect();
    let inside = |range: &Range<usize>, spans: &[Range<usize>]| {
        spans
            .iter()
            .any(|span| span.start <= range.start && range.end <= span.end)
    };
    let mut ranges = Vec::new();
    let mut others = Vec::new();
    for &(id, _) in &details {
        if !locations.iter().any(|location| location.id == id) {
            return None;
        }
    }
    for location in &locations {
        let detail = details.iter().find(|(id, _)| *id == location.id);
        // Data in another file (a data reference), or made of other items.
        let elsewhere = location.reference != 0 || location.method > 1;
        if elsewhere {
            if detail.is_some() {
                return None;
            }
            continue;
        }
        let (space, spans) = match location.method {
            0 => (0..data.len(), mdats.clone()),
            _ => {
                let idat = idat.clone()?;
                (idat.clone(), vec![idat])
            }
        };
        for &(offset, length) in &location.extents {
            let start = space.start.checked_add(usize::try_from(offset).ok()?)?;
            let end = match length {
                0 => space.end,
                length => start.checked_add(usize::try_from(length).ok()?)?,
            };
            if start > end || end > space.end {
                return None;
            }
            let range = start..end;
            match detail {
                Some(&(_, exif)) => {
                    if !inside(&range, &spans) {
                        return None;
                    }
                    ranges.push((exif, range));
                }
                None => others.push(range),
            }
        }
    }
    let overlaps = |a: &Range<usize>, b: &Range<usize>| a.start < b.end && b.start < a.end;
    if ranges
        .iter()
        .any(|(_, range)| others.iter().any(|other| overlaps(range, other)))
    {
        return None;
    }
    Some(ranges)
}

/// Child boxes in `data[span]`: type and contents; `None` when one runs past its
/// parent.
fn boxes(data: &[u8], span: Range<usize>) -> Option<Vec<([u8; 4], Range<usize>)>> {
    if span.end > data.len() || span.start > span.end {
        return None;
    }
    let mut found = Vec::new();
    let mut at = span.start;
    while at < span.end {
        let left = (span.end - at) as u64;
        let size = number(data, at, 4).filter(|_| left >= 8)?;
        let kind: [u8; 4] = data.get(at + 4..at + 8)?.try_into().ok()?;
        let (header, size) = match size {
            0 => (8, left),
            1 => (16, number(data, at + 8, 8).filter(|_| left >= 16)?),
            size => (8, size),
        };
        if size < header || size > left {
            return None;
        }
        // At most `left`, which fits.
        let size = size as usize;
        found.push((kind, at + header as usize..at + size));
        at += size;
    }
    Some(found)
}

/// A big-endian number of up to 8 bytes at `at`.
fn number(data: &[u8], at: usize, bytes: usize) -> Option<u64> {
    if bytes > 8 {
        return None;
    }
    let field = data.get(at..at.checked_add(bytes)?)?;
    Some(
        field
            .iter()
            .fold(0, |sum, byte| (sum << 8) | u64::from(*byte)),
    )
}

/// Reads fields one after another, never past `end`.
struct Fields<'a> {
    data: &'a [u8],
    at: usize,
    end: usize,
}

impl Fields<'_> {
    fn new(data: &[u8], span: Range<usize>) -> Fields<'_> {
        Fields {
            data,
            at: span.start,
            end: span.end.min(data.len()),
        }
    }

    fn take(&mut self, bytes: usize) -> Option<u64> {
        let end = self.at.checked_add(bytes).filter(|&end| end <= self.end)?;
        let value = number(self.data, self.at, bytes)?;
        self.at = end;
        Some(value)
    }

    fn rest(&self) -> Range<usize> {
        self.at.min(self.end)..self.end
    }
}

/// The items in `iinf` holding photo details: their ID, and whether it is EXIF
/// (else XMP).
fn detail_items(data: &[u8], iinf: Range<usize>) -> Option<Vec<(u32, bool)>> {
    let mut fields = Fields::new(data, iinf);
    let version = fields.take(1)?;
    fields.take(3)?;
    fields.take(if version == 0 { 2 } else { 4 })?;
    let mut found = Vec::new();
    for (kind, infe) in boxes(data, fields.rest())? {
        if kind != *b"infe" {
            continue;
        }
        let mut fields = Fields::new(data, infe);
        let version = fields.take(1)?;
        fields.take(3)?;
        // Older entries have no item type, so can't be EXIF or XMP.
        if version < 2 {
            continue;
        }
        let id = fields.take(if version == 2 { 2 } else { 4 })? as u32;
        // The protection index.
        fields.take(2)?;
        let item_type = (fields.take(4)? as u32).to_be_bytes();
        if &item_type == b"Exif" {
            found.push((id, true));
        } else if &item_type == b"mime" {
            // The item's name, then its content type.
            let rest = &data[fields.rest()];
            let content_type = rest.split(|&byte| byte == 0).nth(1).unwrap_or_default();
            if content_type.windows(3).any(|part| part == b"xml") {
                found.push((id, false));
            }
        }
    }
    Some(found)
}

/// Where an item's data is (`iloc`).
struct Location {
    id: u32,
    /// 0: in the file, 1: in `idat`, 2: made of other items.
    method: u64,
    /// 0 for this file.
    reference: u64,
    /// Offset (base included) and length; length 0 runs to the end.
    extents: Vec<(u64, u64)>,
}

fn item_locations(data: &[u8], iloc: Range<usize>) -> Option<Vec<Location>> {
    let mut fields = Fields::new(data, iloc);
    let version = fields.take(1)?;
    fields.take(3)?;
    if version > 2 {
        return None;
    }
    let sizes = fields.take(2)? as usize;
    let field_size = |size: usize| matches!(size, 0 | 4 | 8).then_some(size);
    let offset_size = field_size((sizes >> 12) & 15)?;
    let length_size = field_size((sizes >> 8) & 15)?;
    let base_size = field_size((sizes >> 4) & 15)?;
    let index_size = if version > 0 {
        field_size(sizes & 15)?
    } else {
        0
    };
    let wide = if version < 2 { 2 } else { 4 };
    let count = fields.take(wide)?;
    let mut locations = Vec::new();
    let mut extents_read = 0;
    for _ in 0..count {
        let id = fields.take(wide)? as u32;
        let method = if version > 0 { fields.take(2)? & 15 } else { 0 };
        let reference = fields.take(2)?;
        let base = fields.take(base_size)?;
        let count = fields.take(2)? as usize;
        extents_read += count;
        if extents_read > MAX_EXTENTS {
            return None;
        }
        let mut extents = Vec::with_capacity(count);
        for _ in 0..count {
            fields.take(index_size)?;
            let offset = base.checked_add(fields.take(offset_size)?)?;
            extents.push((offset, fields.take(length_size)?));
        }
        locations.push(Location {
            id,
            method,
            reference,
            extents,
        });
    }
    Some(locations)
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

    /// A small JPEG, with this EXIF orientation if any.
    fn plain(orientation: Option<u16>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
        if let Some(orientation) = orientation {
            encoder.set_exif_metadata(exif(orientation)).unwrap();
        }
        let pixels = image::RgbImage::from_pixel(8, 4, image::Rgb([200, 30, 30]));
        encoder
            .write_image(pixels.as_raw(), 8, 4, image::ExtendedColorType::Rgb8)
            .unwrap();
        bytes
    }

    fn photo(orientation: u16) -> Vec<u8> {
        let mut bytes = plain(Some(orientation));
        // A motion photo's video, or a maker's trailer, after the picture.
        bytes.extend_from_slice(PLACE);
        bytes
    }

    /// `jpeg` with `segments` right after SOI.
    fn with_segments(jpeg: &[u8], segments: &[Vec<u8>]) -> Vec<u8> {
        [&jpeg[..2], &segments.concat(), &jpeg[2..]].concat()
    }

    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let length = (body.len() + 2) as u16;
        [&[0xFF, marker][..], &length.to_be_bytes(), body].concat()
    }

    fn contains(bytes: &[u8], part: &[u8]) -> bool {
        bytes.windows(part.len()).any(|window| window == part)
    }

    fn orientation(bytes: &[u8]) -> Orientation {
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
        assert_eq!(orientation(&stripped), Orientation::Rotate90);
        let picture = image::load_from_memory(&stripped).unwrap();
        assert_eq!((picture.width(), picture.height()), (8, 4));
        // Upright already: no EXIF at all.
        let upright = strip_jpeg(&photo(1)).unwrap();
        assert!(!contains(&upright, b"Exif"));
    }

    #[test]
    fn jpeg_thumbnails_go_but_jfif_stays() {
        // JFIF with a 1x1 thumbnail, then a JFXX thumbnail that is a JPEG with EXIF.
        let thumbnail = [&b"JFIF\0\x01\x02\0\0\x01\0\x01\x01\x01"[..], &PLACE[..3]].concat();
        let jfxx = [&b"JFXX\0\x10"[..], &plain(Some(6))].concat();
        let original = with_segments(
            &plain(None),
            &[segment(0xE0, &thumbnail), segment(0xE0, &jfxx)],
        );
        let stripped = strip_jpeg(&original).unwrap();
        assert!(!contains(&stripped, b"JFXX") && !contains(&stripped, b"Phone7"));
        assert!(!contains(&stripped, &PLACE[..3]));
        assert!(stripped[2..].starts_with(&segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0")));
        image::load_from_memory(&stripped).unwrap();
    }

    #[test]
    fn multi_picture_jpegs_keep_only_the_first() {
        // An MPF index and a second picture (gain map or stereo pair) after the first.
        let mpf = segment(0xE2, &[&b"MPF\0"[..], PLACE].concat());
        let original = [with_segments(&plain(Some(6)), &[mpf]), plain(Some(3))].concat();
        let stripped = strip_jpeg(&original).unwrap();
        assert!(!contains(&stripped, b"MPF\0") && !contains(&stripped, PLACE));
        let ends = stripped.windows(2).filter(|w| *w == [0xFF, 0xD9]).count();
        assert_eq!(ends, 1, "one picture");
        assert_eq!(orientation(&stripped), Orientation::Rotate90);
        image::load_from_memory(&stripped).unwrap();
    }

    #[test]
    fn orientation_only_in_xmp_is_kept() {
        let xmp = [
            &b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta tiff:Orientation=\"8\">"[..],
            PLACE,
        ]
        .concat();
        let original = with_segments(&plain(None), &[segment(0xE1, &xmp)]);
        let stripped = strip_jpeg(&original).unwrap();
        assert!(!contains(&stripped, PLACE) && !contains(&stripped, b"xmpmeta"));
        assert_eq!(orientation(&stripped), Orientation::Rotate270);
        let element = b"<tiff:Orientation>6</tiff:Orientation>";
        assert_eq!(orientation_in_xmp(element), Some(Orientation::Rotate90));
    }

    #[test]
    fn only_photos_change_and_broken_ones_are_refused() {
        assert!(!contains(&strip(photo(6)).unwrap(), PLACE));
        assert_eq!(strip(b"hello".to_vec()).unwrap(), b"hello");
        let png = b"\x89PNG\r\n\x1a\n52N-4E-somewhere".to_vec();
        assert_eq!(strip(png.clone()).unwrap(), png);
        // A segment running past the end, or a bad length.
        let original = photo(6);
        assert_eq!(strip(original[..30].to_vec()), None);
        assert_eq!(strip(b"\xFF\xD8\xFF\xE1\0\x01".to_vec()), None);
        assert_eq!(strip(b"\xFF\xD8garbage".to_vec()), None);
    }

    #[test]
    fn broken_jpegs_never_panic() {
        let original = with_segments(
            &photo(6),
            &[segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0")],
        );
        for end in 0..original.len() {
            let _ = strip(original[..end].to_vec());
        }
        for at in 0..original.len() {
            for value in [0x00, 0x01, 0xD9, 0xDA, 0xE0, 0xFF] {
                let mut bytes = original.clone();
                bytes[at] = value;
                let _ = strip(bytes);
            }
        }
    }

    #[test]
    fn a_live_photo_goes_as_a_stripped_copy() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("IMG_1.jpg");
        std::fs::write(&path, photo(6)).unwrap();
        let copy = stripped_copy(path.clone(), "IMG_1.jpg").unwrap();
        assert_ne!(copy, path);
        assert_eq!(copy.file_name(), path.file_name());
        let bytes = std::fs::read(&copy).unwrap();
        assert!(!contains(&bytes, PLACE));
        crate::files::discard(&copy);
        // Not a photo: offered as it is.
        let notes = data.path().join("notes.txt");
        std::fs::write(&notes, PLACE).unwrap();
        assert_eq!(stripped_copy(notes.clone(), "notes.txt").unwrap(), notes);
        // A broken photo isn't offered.
        let broken = data.path().join("broken.jpg");
        std::fs::write(&broken, b"\xFF\xD8\xFF\xE1\0\x01").unwrap();
        assert!(stripped_copy(broken, "broken.jpg").is_err());
    }

    /// A box.
    fn full(kind: &[u8], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
    }

    const EXIF_ITEM: u8 = 1;
    const XMP_ITEM: u8 = 2;
    const PICTURE: u8 = 3;

    /// A HEIF with an EXIF, an XMP and a picture item. `place` gives each item's
    /// (id, construction method, offset, length) from where `mdat`'s contents
    /// start, which are: EXIF, XMP, picture. `idat` goes in `meta`.
    fn heif(
        brands: &[u8],
        idat: Option<&[u8]>,
        place: impl Fn(u32, &[u8], &[u8]) -> Vec<(u8, u8, u32, u32)>,
    ) -> (Vec<u8>, usize) {
        let exif_item = [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif(6)].concat();
        let xmp = b"<x:xmpmeta>52N-4E</x:xmpmeta>".to_vec();
        let picture = b"PICTURE-DATA".to_vec();
        let infe = |id: u8, kind: &[u8], rest: &[u8]| {
            full(
                b"infe",
                &[&[2, 0, 0, 0, 0, id, 0, 0][..], kind, rest].concat(),
            )
        };
        let iinf = full(
            b"iinf",
            &[
                &[0u8, 0, 0, 0, 0, 3][..],
                &infe(EXIF_ITEM, b"Exif", b"\0"),
                &infe(XMP_ITEM, b"mime", b"\0application/rdf+xml\0"),
                &infe(PICTURE, b"hvc1", b"\0"),
            ]
            .concat(),
        );
        let ftyp = full(b"ftyp", brands);
        let iloc = |mdat_at: u32| {
            let entries = place(mdat_at, &exif_item, &xmp);
            let mut body = vec![1u8, 0, 0, 0, 0x44, 0x00, 0, entries.len() as u8];
            for (id, method, offset, length) in entries {
                body.extend_from_slice(&[0, id, 0, method, 0, 0, 0, 1]);
                body.extend_from_slice(&offset.to_be_bytes());
                body.extend_from_slice(&length.to_be_bytes());
            }
            full(b"iloc", &body)
        };
        let idat = idat.map(|idat| full(b"idat", idat)).unwrap_or_default();
        let meta = |mdat_at| {
            full(
                b"meta",
                &[&[0u8; 4][..], &iinf, &iloc(mdat_at), &idat].concat(),
            )
        };
        let mdat_at = ftyp.len() + meta(0).len() + 8;
        let mdat = full(b"mdat", &[&exif_item[..], &xmp, &picture].concat());
        let file = [ftyp, meta(mdat_at as u32), mdat].concat();
        (file, mdat_at)
    }

    /// The usual layout: every item in `mdat`.
    fn in_mdat(at: u32, exif: &[u8], xmp: &[u8]) -> Vec<(u8, u8, u32, u32)> {
        let (exif, xmp) = (exif.len() as u32, xmp.len() as u32);
        vec![
            (EXIF_ITEM, 0, at, exif),
            (XMP_ITEM, 0, at + exif, xmp),
            (PICTURE, 0, at + exif + xmp, 12),
        ]
    }

    const HEIC: &[u8] = b"heic\0\0\0\0mif1heic";

    #[test]
    fn heic_loses_its_location_in_place() {
        let (original, mdat_at) = heif(HEIC, None, in_mdat);
        assert!(is_heif(&original) && contains(&original, PLACE));
        let mut stripped = original.clone();
        assert!(strip_heif(&mut stripped));
        assert_eq!(stripped.len(), original.len());
        assert!(!contains(&stripped, PLACE) && !contains(&stripped, b"52N-4E"));
        assert!(!contains(&stripped, b"Phone7"));
        assert!(contains(&stripped, b"PICTURE-DATA"));
        assert_eq!(
            stripped[..mdat_at],
            original[..mdat_at],
            "nothing else moved"
        );
    }

    #[test]
    fn heif_is_known_by_a_compatible_brand() {
        let (original, _) = heif(b"isom\0\0\0\0isommif1", None, in_mdat);
        assert!(is_heif(&original));
        assert!(!contains(&strip(original).unwrap(), PLACE));
        assert!(!is_heif(&full(b"ftyp", b"isom\0\0\0\0isommp41")));
    }

    #[test]
    fn heic_details_in_idat_are_blanked_there() {
        let idat = [&exif(6)[..], b"!"].concat();
        let length = idat.len() as u32;
        let (original, mdat_at) = heif(HEIC, Some(&idat), |at, exif, xmp| {
            let mut items = in_mdat(at, exif, xmp);
            items[0] = (EXIF_ITEM, 1, 0, length - 1);
            items
        });
        let mut stripped = original.clone();
        assert!(strip_heif(&mut stripped));
        assert!(contains(&original[..mdat_at], PLACE));
        assert!(!contains(&stripped[..mdat_at], PLACE));
    }

    /// Each layout is refused, and the file is left as it was.
    fn refused(file: Vec<u8>) {
        let mut bytes = file.clone();
        assert!(!strip_heif(&mut bytes));
        assert_eq!(bytes, file);
        assert_eq!(strip(file), None);
    }

    #[test]
    fn heic_details_that_cant_be_isolated_are_refused() {
        // Made of other items.
        refused(
            heif(HEIC, None, |at, exif, xmp| {
                let mut items = in_mdat(at, exif, xmp);
                items[0].1 = 2;
                items
            })
            .0,
        );
        // In idat, without an idat.
        refused(
            heif(HEIC, None, |at, exif, xmp| {
                let mut items = in_mdat(at, exif, xmp);
                items[0].1 = 1;
                items
            })
            .0,
        );
        // Sharing bytes with the picture.
        refused(
            heif(HEIC, None, |at, exif, xmp| {
                let mut items = in_mdat(at, exif, xmp);
                items[1].3 += 4;
                items
            })
            .0,
        );
        // Pointing at the boxes before mdat.
        refused(
            heif(HEIC, None, |at, exif, xmp| {
                let mut items = in_mdat(at, exif, xmp);
                items[0].2 = 0;
                items
            })
            .0,
        );
        // The XMP fits, but the EXIF runs past the end: nothing is written.
        refused(
            heif(HEIC, None, |at, exif, xmp| {
                let mut items = in_mdat(at, exif, xmp);
                items[0].3 = 1 << 30;
                items
            })
            .0,
        );
        // EXIF without a location.
        refused(
            heif(HEIC, None, |at, exif, xmp| {
                in_mdat(at, exif, xmp)[1..].to_vec()
            })
            .0,
        );
    }

    #[test]
    fn broken_heics_never_panic_or_run_long() {
        let (original, _) = heif(HEIC, None, in_mdat);
        for end in 0..original.len() {
            let _ = strip(original[..end].to_vec());
        }
        for at in 0..original.len() {
            for value in [0x00, 0x01, 0x08, 0x44, 0x80, 0xFF] {
                let mut bytes = original.clone();
                bytes[at] = value;
                let _ = strip(bytes);
            }
        }
        // A meta box too small for its own header.
        let tiny = [full(b"ftyp", HEIC), full(b"meta", b"")].concat();
        refused(tiny);
        // Size 0 (to the end) inside a parent, and huge extent counts with
        // zero-sized fields: refused, not looped over.
        let iloc = full(
            b"iloc",
            &[1, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0, 1, 0, 0, 0, 0, 0xFF, 0xFF],
        );
        let iinf = full(
            b"iinf",
            &[
                &[0u8, 0, 0, 0, 0, 1][..],
                &full(
                    b"infe",
                    &[2, 0, 0, 0, 0, 1, 0, 0, b'E', b'x', b'i', b'f', 0],
                ),
            ]
            .concat(),
        );
        let many = [
            full(b"ftyp", HEIC),
            full(b"meta", &[&[0u8; 4][..], &iinf, &iloc].concat()),
        ]
        .concat();
        refused(many);
        let to_end = [
            full(b"ftyp", HEIC),
            full(b"meta", &[0, 0, 0, 0, 0, 0, 0, 0, b'i', b'i']),
        ]
        .concat();
        let _ = strip(to_end);
    }
}
