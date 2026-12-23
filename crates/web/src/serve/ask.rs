//! What a client writes that wants to change something: the conditions of
//! `If`, and the little that comes as XML.

use quick_xml::NsReader;
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;

/// Conditions that all have to be met. A header has some of these, and one
/// is enough.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Claim {
    /// The address they are about, if it is another than that of the
    /// request.
    pub(super) of: Option<String>,
    pub(super) all: Vec<Condition>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Condition {
    /// It is to be so, or with `Not` before it, not to be so.
    pub(super) is: bool,
    pub(super) state: State,
}

/// What a condition is about.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum State {
    /// The client holds the lock of this token.
    Token(String),
    /// The file has this tag.
    Tag(String),
}

/// Reads the header `If`. `None` if it is not written as one.
pub(super) fn claims(header: &str) -> Option<Vec<Claim>> {
    let mut claims = Vec::new();
    let mut of = None;
    let mut rest = header.trim_start();
    while !rest.is_empty() {
        if let Some(tagged) = rest.strip_prefix('<') {
            let (address, after) = tagged.split_once('>')?;
            of = Some(address.to_owned());
            rest = after.trim_start();
            if !rest.starts_with('(') {
                return None;
            }
            continue;
        }
        rest = rest.strip_prefix('(')?.trim_start();
        let mut all = Vec::new();
        while !rest.starts_with(')') {
            let positive = strip_not(rest);
            let is = positive.is_none();
            rest = positive.unwrap_or(rest);
            let (state, after) = if let Some(token) = rest.strip_prefix('<') {
                let (token, after) = token.split_once('>')?;
                (State::Token(token.to_owned()), after)
            } else {
                let (tag, after) = rest.strip_prefix('[')?.split_once(']')?;
                (State::Tag(tag.trim().to_owned()), after)
            };
            all.push(Condition { is, state });
            rest = after.trim_start();
        }
        if all.is_empty() {
            return None;
        }
        claims.push(Claim {
            of: of.clone(),
            all,
        });
        rest = rest.strip_prefix(')')?.trim_start();
    }
    (!claims.is_empty()).then_some(claims)
}

fn strip_not(text: &str) -> Option<&str> {
    let (not, rest) = text.split_at_checked(3)?;
    not.eq_ignore_ascii_case("not").then(|| rest.trim_start())
}

/// What a client asks for with `LOCK`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Wanted {
    /// Others may hold one too.
    pub(super) shared: bool,
    /// Who asks, in the words of the client.
    pub(super) owner: String,
}

const DAV: &str = "DAV:";

/// Reads what comes with `LOCK`. `None` if it is something else.
pub(super) fn wanted(text: &str) -> Option<Wanted> {
    let mut wanted = Wanted::default();
    let (mut is_lock, mut in_owner) = (false, 0_usize);
    let mut reader = NsReader::from_str(text);
    loop {
        let (space, event) = reader.read_resolved_event().ok()?;
        let is_dav = matches!(space, ResolveResult::Bound(space) if space.as_ref() == DAV);
        match event {
            Event::Start(tag) if in_owner == 0 && is_dav => match tag.local_name().as_ref() {
                "lockinfo" => is_lock = true,
                "shared" => wanted.shared = true,
                "owner" => in_owner = 1,
                _ => {}
            },
            Event::Empty(tag) if in_owner == 0 && is_dav => {
                wanted.shared |= tag.local_name().as_ref() == "shared";
            }
            Event::Start(_) if in_owner > 0 => in_owner += 1,
            Event::End(_) => in_owner = in_owner.saturating_sub(1),
            Event::Text(text) if in_owner > 0 => {
                wanted.owner.push_str(text.trim());
            }
            Event::Eof => return is_lock.then_some(wanted),
            _ => {}
        }
    }
}

/// Whether `body` is a document, with all that is opened in it closed and
/// every name in a space that it declares.
pub(super) fn is_xml(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let mut reader = NsReader::from_str(text);
    let (mut open, mut any) = (0_usize, false);
    loop {
        let Ok((space, event)) = reader.read_resolved_event() else {
            return false;
        };
        let tag = match &event {
            Event::Start(tag) => {
                open += 1;
                tag
            }
            Event::Empty(tag) => tag,
            Event::End(_) => {
                open -= 1;
                continue;
            }
            Event::Eof => return any && open == 0,
            _ => continue,
        };
        any = true;
        // Only the space of names without a prefix can be none.
        let odd = tag.attributes().any(|attribute| {
            attribute.map_or(true, |a| {
                a.value.is_empty() && a.key.as_ref().starts_with("xmlns:")
            })
        });
        if odd || matches!(space, ResolveResult::Unknown(_)) {
            return false;
        }
    }
}

/// Whether a client asks how much room there is, by the names RFC 4331 gives
/// that. To whoever asks for all that is known it is not said.
pub(super) fn wants_room(body: &[u8]) -> bool {
    let mut reader = NsReader::from_str(std::str::from_utf8(body).unwrap_or_default());
    loop {
        match reader.read_resolved_event() {
            Ok((_, Event::Eof)) | Err(_) => return false,
            Ok((ResolveResult::Bound(space), Event::Start(tag) | Event::Empty(tag)))
                if space.as_ref() == DAV
                    && matches!(
                        tag.local_name().as_ref(),
                        "quota-available-bytes" | "quota-used-bytes"
                    ) =>
            {
                return true;
            }
            Ok(_) => {}
        }
    }
}

/// The name of a property, and the space it is of.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Property {
    pub(super) space: String,
    pub(super) name: String,
}

/// The properties that come with `PROPPATCH`, to be set or to be removed.
/// `None` if something else came.
pub(super) fn properties(text: &str) -> Option<Vec<Property>> {
    let mut found = Vec::new();
    let mut within: Vec<String> = Vec::new();
    let mut reader = NsReader::from_str(text);
    loop {
        let (space, event) = reader.read_resolved_event().ok()?;
        let space = match space {
            ResolveResult::Bound(space) => space.as_ref().to_owned(),
            ResolveResult::Unbound => String::new(),
            ResolveResult::Unknown(_) => return None,
        };
        let (tag, opens) = match event {
            Event::Start(tag) => (tag, true),
            Event::Empty(tag) => (tag, false),
            Event::End(_) => {
                within.pop();
                continue;
            }
            Event::Eof => return (!found.is_empty()).then_some(found),
            _ => continue,
        };
        let name = tag.local_name().as_ref().to_owned();
        if within.is_empty() && (name != "propertyupdate" || space != DAV) {
            return None;
        }
        // propertyupdate, set or remove, prop, and then the property.
        if within.len() == 3 && within[2] == "prop" {
            let name = name.clone();
            found.push(Property { space, name });
        }
        if opens {
            within.push(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(token: &str) -> Condition {
        Condition {
            is: true,
            state: State::Token(token.into()),
        }
    }

    fn tag(tag: &str) -> Condition {
        Condition {
            is: true,
            state: State::Tag(tag.into()),
        }
    }

    #[test]
    fn a_document_is_told_from_what_is_none() {
        for is in [
            "<a/>",
            "<?xml version=\"1.0\"?><D:a xmlns:D=\"DAV:\"><b xmlns=\"\"/>x</D:a>",
        ] {
            assert!(is_xml(is.as_bytes()), "{is}");
        }
        for is_not in [
            "",
            "text",
            "<a>",
            "<a></b>",
            "</a>",
            "<D:a/>",
            "<a xmlns:b=\"\"/>",
        ] {
            assert!(!is_xml(is_not.as_bytes()), "{is_not}");
        }
        assert!(!is_xml(b"<a>\xff</a>"));
    }

    #[test]
    fn conditions_are_read() {
        let read = claims("(<urn:a> [\"x y\"]) (Not <DAV:no-lock>[W/\"z\"])").unwrap();
        let not = Condition {
            is: false,
            ..token("DAV:no-lock")
        };
        let of = None;
        let expected = [
            Claim {
                of: of.clone(),
                all: vec![token("urn:a"), tag("\"x y\"")],
            },
            Claim {
                of,
                all: vec![not, tag("W/\"z\"")],
            },
        ];
        assert_eq!(read, expected);
        let read = claims("<http://h/a> (<t>) (<u>) </b>([\"e\"])").unwrap();
        let of: Vec<_> = read.iter().map(|claim| claim.of.as_deref()).collect();
        assert_eq!(of, [Some("http://h/a"), Some("http://h/a"), Some("/b")]);
        for wrong in [
            "", "(", "()", "(<a>", "<a>", "(<a)", "(a)", "nothing", "(<a>) x", "(Not)", "é",
        ] {
            assert_eq!(claims(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_wish_for_a_lock_is_read() {
        let text = r#"<?xml version="1.0"?><x:lockinfo xmlns:x="DAV:"><x:lockscope>
            <x:exclusive/></x:lockscope><x:locktype><x:write/></x:locktype>
            <x:owner><x:href>http://ann/</x:href> &amp; so</x:owner></x:lockinfo>"#;
        let read = wanted(text).unwrap();
        assert!(!read.shared);
        assert!(read.owner.starts_with("http://ann/"), "{}", read.owner);
        let text = r#"<lockinfo xmlns="DAV:"><lockscope><shared/></lockscope></lockinfo>"#;
        assert!(wanted(text).unwrap().shared);
        for wrong in [
            "",
            "<lockinfo/>",
            "<a xmlns=\"DAV:\"/>",
            "<lockinfo xmlns=\"DAV:\"><a></lockinfo>",
        ] {
            assert_eq!(wanted(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn the_names_of_properties_are_read() {
        let text = r#"<D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:z"><D:set><D:prop>
            <Z:One>1<Z:in/></Z:One><plain/></D:prop></D:set>
            <D:remove><D:prop><D:getetag/></D:prop></D:remove></D:propertyupdate>"#;
        let read = properties(text).unwrap();
        let read: Vec<_> = read
            .iter()
            .map(|p| (p.space.as_str(), p.name.as_str()))
            .collect();
        assert_eq!(read, [("urn:z", "One"), ("", "plain"), ("DAV:", "getetag")]);
        for wrong in [
            "",
            "<propertyupdate/>",
            "<D:propertyupdate xmlns:D=\"DAV:\"/>",
            "<D:propertyupdate xmlns:D=\"DAV:\"><D:set><D:prop><Q:a/></D:prop></D:set></D:propertyupdate>",
        ] {
            assert_eq!(properties(wrong), None, "{wrong}");
        }
    }
}
