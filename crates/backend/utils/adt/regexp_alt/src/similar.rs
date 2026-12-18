//! SQL similar to wraps a pattern in whole-string anchors. For a boolean
//! test with a wildcard at each end, search for the body directly. This
//! is only reached after the normal classifier and RE2 compilation.

use super::program::Program;

fn literal(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(|b| {
        (b' '..=b'~').contains(b) && !b".^$*+?()[]{}|\\".contains(b)
    })
}

pub(super) fn compile(pattern: &[u8]) -> Option<Program> {
    let body = pattern.strip_prefix(b"^(?:.*")?.strip_suffix(b".*)$")?;
    if let Some(open) = body.iter().position(|&b| b == b'[') {
        // An unescaped, positive class of individual ASCII characters.
        // Neither range interpretation nor locale-specific classes apply.
        let rest = &body[open + 1..];
        let close = rest.iter().position(|&b| b == b']')?;
        let class = &rest[..close];
        let tail = rest[close + 1..].strip_prefix(b"*")?;
        if !literal(&body[..open]) || !literal(tail) || !literal(class) || class.contains(&b'-') {
            return None;
        }
    } else if !literal(body) {
        return None;
    }
    Program::compile(body).filter(Program::linear)
}

#[cfg(test)]
mod tests {
    use super::compile;

    #[test]
    fn similar_program_checks_literals_classes_and_boundaries() {
        for pat in [r"^(?:.*ab[ =]*cd.*)$", r"^(?:.*ab.*)$"] {
            let p = compile(pat.as_bytes()).expect("literal search");
            assert_eq!(p.exec("α\nabab =cd🙂".as_bytes(), 0, &mut []), Some(true));
            assert_eq!(p.exec(b"", 0, &mut []), Some(false));
        }
        for pat in [
            "^(?:.*.*)$", "^(?:.*a[]*b.*)$", "^(?:.*a[x]*.*)$", "^(?:.*[x]*b.*)$",
            "^(?:.*a[x]*x.*)$", "^(?:.*a[^x]*b.*)$", "^(?:.*a[x-z]*b.*)$",
            "^(?:.*a[[:alpha:]]*b.*)$", "^(?:.*a[🙂]*b.*)$", "^(?:.*a[\t]*b.*)$",
            "^(?:.*a\0b.*)$", "^(?:.*a|b.*)$", "^(?:.*a(b).*)$", r"^(?:.*a\.b.*)$",
            "^(?:.*a.b.*)$", "^(?:ab.*)$", "^(?:.*ab)$",
        ] {
            assert!(compile(pat.as_bytes()).is_none(), "{pat}");
        }
    }
}

#[cfg(all(test, have_re2))]
#[test]
fn similar_program_only_answers_valid_boolean_searches() {
    use crate::{dispatch, set_regex_engine, MatchProgram, REGEX_ENGINE_AUTO};
    use regex_spencer::{REG_ADVANCED, REG_ICASE, REG_NLSTOP, REG_NOSUB};

    mbutils::SetDatabaseEncoding(wchar::PG_UTF8).unwrap();
    set_regex_engine(REGEX_ENGINE_AUTO);
    let pattern = b"^(?:.*aba[ =]*cd.*)$";
    let text = "α\nababa=cd🙂".as_bytes();
    let flags = REG_ADVANCED | REG_NOSUB;
    let re = dispatch(pattern, flags, text).unwrap().expect("RE2 auto");
    assert!(matches!(&re.program, Some(MatchProgram::Contains(_))));
    for s in [text, b"aba=cd" as &[u8], b"aba\tcd", b"aba=cd\n", b""] {
        assert_eq!(re.is_match(s, 0), re.inner.match_at(s, 0, &mut []));
    }
    let mut spans = [(-1, -1)];
    assert!(re.exec(text, 0, &mut spans));
    assert_eq!(spans[0], (0, text.len() as i64));
    assert!(!re.is_match(text, 2));
    for s in [b"ab\0a cd", b"ab\xffa cd"] {
        assert!(dispatch(pattern, flags, s).unwrap().is_none());
    }
    // A worker can serve another database with the same dispatch cache.
    mbutils::SetDatabaseEncoding(wchar::PG_LATIN1).unwrap();
    let latin = dispatch(pattern, flags, b"abc").unwrap();
    mbutils::SetDatabaseEncoding(wchar::PG_UTF8).unwrap();
    assert!(latin.is_none());
    assert!(dispatch(pattern, flags, text).unwrap().is_some());
    for extra in [REG_ICASE, REG_NLSTOP] {
        assert!(dispatch(pattern, flags | extra, text).unwrap().is_none());
    }
}
