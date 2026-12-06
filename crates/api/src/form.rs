//! An HTML form's body, `application/x-www-form-urlencoded`, as a browser sends it for the
//! status page's forms (ADR 0040): `name=value` pairs joined by `&`, `+` for a space and
//! `%XX` for any other byte, the bytes UTF-8.

/// The fields of `body` in order, each name and value decoded.
///
/// # Errors
///
/// When an escape isn't `%` and two hex digits, or a name or value isn't UTF-8 once
/// decoded; the message says which.
pub(crate) fn parse(body: &[u8]) -> Result<Vec<(String, String)>, String> {
    body.split(|&b| b == b'&')
        // A browser sends no empty pair, but `a=1&&b=2` means no more than `a=1&b=2`.
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = match pair.iter().position(|&b| b == b'=') {
                Some(at) => (&pair[..at], &pair[at + 1..]),
                None => (pair, &[][..]),
            };
            Ok((decode(name)?, decode(value)?))
        })
        .collect()
}

/// `text` with `+` as a space and each `%XX` as its byte, read as UTF-8.
fn decode(text: &[u8]) -> Result<String, String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((&first, after)) = rest.split_first() {
        rest = after;
        bytes.push(match first {
            b'+' => b' ',
            b'%' => {
                let byte = rest
                    .get(..2)
                    .and_then(|hex| std::str::from_utf8(hex).ok())
                    .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                    .ok_or_else(|| {
                        "the form has a % that isn't followed by two hex digits".to_string()
                    })?;
                rest = &rest[2..];
                byte
            }
            other => other,
        });
    }
    String::from_utf8(bytes).map_err(|_| "the form's text isn't UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::parse;

    fn fields(body: &str) -> Result<Vec<(String, String)>, String> {
        parse(body.as_bytes())
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn decodes_pluses_and_escapes() {
        assert_eq!(
            fields("dir=%2FVolumes%2FNAS%2Fmy+backups&daily=on&keep=2"),
            Ok(pairs(&[
                ("dir", "/Volumes/NAS/my backups"),
                ("daily", "on"),
                ("keep", "2")
            ]))
        );
        // A literal plus is sent escaped; lower-case hex is read too.
        assert_eq!(fields("dir=a%2Bb%c3%A9"), Ok(pairs(&[("dir", "a+bé")])));
        assert_eq!(
            fields("dir=&keep&&x=1"),
            Ok(pairs(&[("dir", ""), ("keep", ""), ("x", "1")]))
        );
        assert_eq!(fields(""), Ok(Vec::new()));
        // Only the first `=` splits.
        assert_eq!(fields("a=b=c"), Ok(pairs(&[("a", "b=c")])));
    }

    #[test]
    fn refuses_a_bad_escape_or_text_that_isnt_utf_8() {
        for body in [
            "dir=%", "dir=%2", "dir=%zz", "dir=%+1", "dir=%-1x", "d%G1r=x",
        ] {
            let error = fields(body).unwrap_err();
            assert!(error.contains("two hex digits"), "{body}: {error}");
        }
        for body in ["dir=%FF", "dir=%C3", "%80=x"] {
            let error = fields(body).unwrap_err();
            assert!(error.contains("UTF-8"), "{body}: {error}");
        }
    }
}
