//! What a JPEG says in pieces: its colour profile, its XMP, and where a file
//! with several pictures has the others.

use super::header::Header;
use crate::tags::Tags;
use memchr::memmem::{find, rfind};

/// The colour profile, unless some of it is missing.
pub fn profile(header: &Header) -> Option<Vec<u8>> {
    let mut parts = header.icc.clone();
    // Some programs put one in without taking out the one that was there.
    parts.sort_by_key(|part| part.first().copied());
    parts.dedup_by_key(|part| part.first().copied());
    let count = *parts.first()?.get(1)?;
    let whole: Vec<&[u8]> = parts.iter().filter_map(|part| part.get(2..)).collect();
    (whole.len() >= count.into()).then(|| whole.concat())
}

/// The XMP as one packet.
pub fn xmp(header: &Header) -> Option<Vec<u8>> {
    let first = header.xmp?;
    let joined = extension(header, first).and_then(|more| join(first, &more));
    Some(joined.unwrap_or_else(|| first.to_vec()))
}

/// What didn't fit into one marker: a packet of its own, which the first one
/// names. It ends where a piece is missing.
fn extension(header: &Header, first: &[u8]) -> Option<Vec<u8>> {
    let mut parts = Vec::new();
    for part in &header.more_xmp {
        let (name, part) = part.split_at_checked(32)?;
        let (_, part) = part.split_first_chunk::<4>()?;
        let (at, part) = part.split_first_chunk::<4>()?;
        if find(first, name).is_some() {
            parts.push((u32::from_be_bytes(*at) as usize, part));
        }
    }
    parts.sort_by_key(|(at, _)| *at);
    let mut whole = Vec::new();
    for (at, part) in parts {
        if at == whole.len() {
            whole.extend_from_slice(part);
        }
    }
    Some(whole)
}

/// The first packet with the descriptions of the second behind its own, and
/// without the name it had for it.
fn join(first: &[u8], second: &[u8]) -> Option<Vec<u8>> {
    let start = find(second, b"<rdf:RDF")?;
    let start = start + find(&second[start..], b">")? + 1;
    let inner = second.get(start..rfind(second, b"</rdf:RDF>")?)?;
    let end = rfind(first, b"</rdf:RDF>")?;
    let (before, after) = without_name(&first[..end])?;
    Some([before, after, inner, &first[end..]].concat())
}

/// What is before and after the name of a second packet, an attribute or an
/// element.
fn without_name(xmp: &[u8]) -> Option<(&[u8], &[u8])> {
    const NAME: &[u8] = b"xmpNote:HasExtendedXMP";
    let start = find(xmp, NAME)?;
    let (before, rest) = (&xmp[..start], &xmp[start + NAME.len()..]);
    if let Some(before) = before.strip_suffix(b"<") {
        let end = find(rest, NAME)? + NAME.len() + 1;
        return Some((before, rest.get(end..)?));
    }
    let quote = rest.get(1..2)?;
    let end = 2 + find(&rest[2..], quote)? + 1;
    Some((before, &rest[end..]))
}

/// Where the pictures in the file begin. Previews and the maps that brighten
/// a picture are in its index too, as other types, and aren't pages.
pub fn pages(file: &[u8], header: &Header) -> Vec<usize> {
    let list = || {
        let (index, start) = header.index?;
        let (tags, first) = Tags::new(index)?;
        let entries = *tags.directory(first).find(0xb002)?;
        let entry = |i: usize| {
            let part = |n: usize| tags.u32(entries.at + i * 16 + n);
            Some((part(0)? & 0xff_ffff, start + part(8)? as usize))
        };
        let of_equal_standing = |&(kind, at): &(u32, usize)| {
            matches!(kind, 0x03_0000 | 0x02_0001..=0x02_0003)
                && file.get(at..).is_some_and(|f| f.starts_with(&[0xff, 0xd8]))
        };
        let others = (1..entries.count / 16).map_while(entry);
        Some(others.filter(of_equal_standing).map(|(_, at)| at).collect())
    };
    let others: Vec<usize> = list().unwrap_or_default();
    [vec![0], others].concat()
}
