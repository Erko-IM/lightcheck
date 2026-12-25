//! XMP, which is XML with what programs have to say about a picture, and what
//! has to go from it on the way into another file.

use resvg::usvg::roxmltree::Document;

/// Without the old file's turn, which macOS would turn upright pixels by once
/// more, and with `place` false without where the photo was taken. None at all
/// if it can't be made out.
pub fn for_upright(xmp: &[u8], place: bool) -> Option<Vec<u8>> {
    without(xmp, |name, _| {
        if place {
            return name == "Orientation";
        }
        let name = name.to_lowercase();
        let parts = [
            "gps",
            "latitude",
            "longitude",
            "longtitude",
            "altitude",
            "location",
        ];
        parts.iter().any(|part| name.contains(part))
            || matches!(
                &*name,
                "orientation" | "city" | "state" | "country" | "countrycode"
            )
    })
}

/// Of a raw file, without how Camera Raw was to develop it. It would do so to
/// what was made of it once more.
pub fn developed(xmp: &[u8]) -> Option<Vec<u8>> {
    const SETTINGS: &str = "http://ns.adobe.com/camera-raw-settings/1.0/";
    without(xmp, |_, space| space == Some(SETTINGS))
}

/// Without every element and attribute whose name and namespace `goes`, and
/// without the room that is left behind them for changes in place.
fn without(xmp: &[u8], goes: impl Fn(&str, Option<&str>) -> bool) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(xmp).ok()?.trim_end_matches('\0');
    // The parser compares every attribute of an element with those before it,
    // and copies the names of all spaces for each element that adds one.
    if text.split('<').any(|part| part.matches('=').count() > 4096)
        || text.matches("xmlns").count() > 4096
    {
        return None;
    }
    let xml = Document::parse(text).ok()?;
    let end = xml.root_element().range().end;
    let room = text[end..].len() - text[end..].trim_start().len();
    let mut places = Vec::new();
    places.push(end..end + room);
    for node in xml.descendants() {
        let name = node.tag_name();
        if goes(name.name(), name.namespace()) {
            places.push(node.range());
        }
        let said = node.attributes();
        let said = said.filter(|said| goes(said.name(), said.namespace()));
        places.extend(said.map(|said| said.range()));
    }
    places.sort_by_key(|place| place.start);
    let (mut out, mut at) = (String::new(), 0);
    for place in places {
        // One inside another is gone with it.
        if place.start >= at {
            out.push_str(&text[at..place.start]);
            at = place.end;
        }
    }
    out.push_str(&text[at..]);
    Some(out.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As Lightroom writes it.
    const WHOLE: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
        <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
        <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
        <rdf:Description xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" \
        xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" \
        xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" \
        xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\" \
        xmp:Rating=\"4\" tiff:Orientation=\"8\" exif:GPSLatitude=\"59,26.2N\" \
        crs:Exposure2012=\"+1.00\"><crs:ToneCurvePV2012><rdf:Seq>\
        <rdf:li>0, 0</rdf:li></rdf:Seq></crs:ToneCurvePV2012>\
        </rdf:Description></rdf:RDF></x:xmpmeta>\n   \n   <?xpacket end=\"w\"?>";

    fn has(xmp: Option<Vec<u8>>) -> [bool; 5] {
        let text = String::from_utf8(xmp.unwrap()).unwrap();
        assert!(Document::parse(&text).is_ok(), "{text}");
        assert!(
            text.ends_with("</x:xmpmeta><?xpacket end=\"w\"?>"),
            "{text}"
        );
        ["Rating", "Orientation", "GPS", "+1.00", "0, 0"].map(|part| text.contains(part))
    }

    #[test]
    fn only_what_would_be_wrong_of_the_new_file_goes() {
        let whole = WHOLE.as_bytes();
        assert_eq!(
            has(for_upright(whole, true)),
            [true, false, true, true, true]
        );
        assert_eq!(
            has(for_upright(whole, false)),
            [true, false, false, true, true]
        );
        assert_eq!(has(developed(whole)), [true, true, true, false, false]);
        assert_eq!(for_upright(b"<x:xmpmeta", true), None);
    }
}
