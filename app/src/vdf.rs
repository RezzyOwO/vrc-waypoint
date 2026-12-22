//! Minimal, span-preserving reader/editor for Valve's text KeyValues (VDF) files.
//!
//! We only ever change one value (`LaunchOptions` of one app) and must keep the
//! rest of the file byte-identical (spike S7: LF-only, tab-indented). So instead of
//! parsing into a tree and re-serialising, we tokenise with byte spans and splice
//! the single value in place. Anything that doesn't parse cleanly aborts.

use anyhow::{anyhow, bail, Context, Result};

#[derive(Debug, Clone)]
enum Tok {
    /// A quoted or bare string. `inner` = byte span of the content (without quotes).
    Str {
        start: usize,
        inner: (usize, usize),
        end: usize,
        value: String,
    },
    Open {
        start: usize,
    },
    Close,
}

fn tokenize(text: &str) -> Result<Vec<Tok>> {
    let b = text.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => {
                out.push(Tok::Open { start: i });
                i += 1;
            }
            b'}' => {
                out.push(Tok::Close);
                i += 1;
            }
            // conditionals like [$WIN32] are skipped
            b'[' => {
                while i < b.len() && b[i] != b']' && b[i] != b'\n' {
                    i += 1;
                }
                if b.get(i) != Some(&b']') {
                    bail!("unterminated [condition] at byte {i}");
                }
                i += 1;
            }
            b'"' => {
                let start = i;
                i += 1;
                let inner_start = i;
                let mut value = String::new();
                loop {
                    let Some(&c) = b.get(i) else {
                        bail!("unterminated string starting at byte {start}");
                    };
                    match c {
                        b'"' => break,
                        b'\\' => {
                            let Some(&n) = b.get(i + 1) else {
                                bail!("unterminated escape at byte {i}");
                            };
                            match n {
                                b'\\' => value.push('\\'),
                                b'"' => value.push('"'),
                                b'n' => value.push('\n'),
                                b't' => value.push('\t'),
                                _ => {
                                    // unknown escape: keep literally (matches Valve's lenient reader)
                                    value.push('\\');
                                    i += 1;
                                    continue;
                                }
                            }
                            i += 2;
                        }
                        _ => {
                            // copy one UTF-8 char
                            let ch = text[i..].chars().next().expect("char boundary");
                            value.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                }
                let inner = (inner_start, i);
                i += 1; // closing quote
                out.push(Tok::Str {
                    start,
                    inner,
                    end: i,
                    value,
                });
            }
            _ => {
                let start = i;
                while i < b.len()
                    && !matches!(b[i], b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'"')
                {
                    i += 1;
                }
                let value = text[start..i].to_owned();
                out.push(Tok::Str {
                    start,
                    inner: (start, i),
                    end: i,
                    value,
                });
            }
        }
    }
    Ok(out)
}

#[derive(Debug)]
struct Node {
    key: String,
    key_start: usize,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Value {
        inner: (usize, usize),
        end: usize,
        value: String,
    },
    Object {
        open: usize,
        children: Vec<Node>,
    },
}

fn parse(text: &str) -> Result<Vec<Node>> {
    let toks = tokenize(text)?;
    let mut pos = 0;
    let nodes = parse_list(&toks, &mut pos, None)?;
    if pos != toks.len() {
        bail!("unexpected '}}' at top level");
    }
    Ok(nodes)
}

fn parse_list(toks: &[Tok], pos: &mut usize, open: Option<usize>) -> Result<Vec<Node>> {
    let mut nodes = Vec::new();
    loop {
        match toks.get(*pos) {
            None => {
                if let Some(o) = open {
                    bail!("block opened at byte {o} is never closed");
                }
                return Ok(nodes);
            }
            Some(Tok::Close) => {
                if open.is_none() {
                    bail!("unexpected '}}'");
                }
                return Ok(nodes);
            }
            Some(Tok::Open { start }) => bail!("unexpected '{{' at byte {start}"),
            Some(Tok::Str { start, value, .. }) => {
                let key = value.clone();
                let key_start = *start;
                *pos += 1;
                match toks.get(*pos) {
                    Some(Tok::Str {
                        inner, end, value, ..
                    }) => {
                        nodes.push(Node {
                            key,
                            key_start,
                            kind: Kind::Value {
                                inner: *inner,
                                end: *end,
                                value: value.clone(),
                            },
                        });
                        *pos += 1;
                    }
                    Some(Tok::Open { start: open_at }) => {
                        let open_at = *open_at;
                        *pos += 1;
                        let children = parse_list(toks, pos, Some(open_at))?;
                        if !matches!(toks.get(*pos), Some(Tok::Close)) {
                            bail!("block opened at byte {open_at} is never closed");
                        }
                        *pos += 1;
                        nodes.push(Node {
                            key,
                            key_start,
                            kind: Kind::Object {
                                open: open_at,
                                children,
                            },
                        });
                    }
                    _ => bail!("key {:?} at byte {key_start} has no value", key),
                }
            }
        }
    }
}

/// Find exactly one child with this key (case-insensitive, like Steam).
fn child<'a>(nodes: &'a [Node], key: &str) -> Result<Option<&'a Node>> {
    let mut found = nodes.iter().filter(|n| n.key.eq_ignore_ascii_case(key));
    let first = found.next();
    if found.next().is_some() {
        bail!("key {key:?} appears more than once; refusing to guess");
    }
    Ok(first)
}

fn object_children<'a>(n: &'a Node, what: &str) -> Result<&'a [Node]> {
    match &n.kind {
        Kind::Object { children, .. } => Ok(children),
        Kind::Value { .. } => bail!("{what} is a value, expected a block"),
    }
}

/// Path inside `localconfig.vdf` to the per-app blocks.
const APPS_PATH: [&str; 5] = ["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"];
const LAUNCH_OPTIONS: &str = "LaunchOptions";

fn find_app<'a>(roots: &'a [Node], app_id: &str) -> Result<&'a Node> {
    let mut level = roots;
    for key in APPS_PATH {
        let n = child(level, key)?
            .ok_or_else(|| anyhow!("missing block {key:?} in localconfig.vdf"))?;
        level = object_children(n, key)?;
    }
    child(level, app_id)?.ok_or_else(|| {
        anyhow!("app {app_id} not found in localconfig.vdf (start the game once from Steam on this account)")
    })
}

/// Current `LaunchOptions` of `app_id`. `None` = no such key.
pub fn get_launch_options(text: &str, app_id: &str) -> Result<Option<String>> {
    let roots = parse(text).context("localconfig.vdf does not parse")?;
    let app = find_app(&roots, app_id)?;
    match child(object_children(app, app_id)?, LAUNCH_OPTIONS)? {
        None => Ok(None),
        Some(Node {
            kind: Kind::Value { value, .. },
            ..
        }) => Ok(Some(value.clone())),
        Some(_) => bail!("LaunchOptions is a block, expected a value"),
    }
}

/// Escape a value the way Steam writes it.
pub fn escape(value: &str) -> String {
    let mut s = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => s.push_str("\\\\"),
            '"' => s.push_str("\\\""),
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            _ => s.push(c),
        }
    }
    s
}

/// Return a copy of `text` with `LaunchOptions` of `app_id` set to `value`
/// (`None` removes the line). Everything else stays byte-identical. The result is
/// re-parsed and checked before it is returned.
pub fn set_launch_options(text: &str, app_id: &str, value: Option<&str>) -> Result<String> {
    let roots = parse(text).context("localconfig.vdf does not parse")?;
    let app = find_app(&roots, app_id)?;
    let Kind::Object { open, children, .. } = &app.kind else {
        bail!("app {app_id} is a value, expected a block");
    };
    let existing = child(children, LAUNCH_OPTIONS)?;

    let out = match (existing, value) {
        (None, None) => text.to_owned(),
        (
            Some(Node {
                kind: Kind::Value { inner, .. },
                ..
            }),
            Some(v),
        ) => {
            // only the value text between the quotes changes
            let (a, b) = *inner;
            if text.as_bytes().get(a.wrapping_sub(1)) != Some(&b'"') {
                bail!("LaunchOptions value is not quoted; refusing to edit");
            }
            format!("{}{}{}", &text[..a], escape(v), &text[b..])
        }
        (
            Some(
                node @ Node {
                    kind: Kind::Value { end, .. },
                    ..
                },
            ),
            None,
        ) => {
            // remove the whole line, including its indentation and line ending
            let line_start = text[..node.key_start].rfind('\n').map_or(0, |p| p + 1);
            if !text[line_start..node.key_start]
                .bytes()
                .all(|c| c == b' ' || c == b'\t')
            {
                bail!("LaunchOptions shares its line with other keys; refusing to edit");
            }
            let after = &text[*end..];
            let rest_of_line = after.find('\n').map_or(after.len(), |p| p + 1);
            if !after[..rest_of_line]
                .bytes()
                .all(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
            {
                bail!("LaunchOptions shares its line with other keys; refusing to edit");
            }
            format!("{}{}", &text[..line_start], &text[*end + rest_of_line..])
        }
        (None, Some(v)) => {
            // insert a new line right after the app block's opening brace
            let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let after_open = &text[*open + 1..];
            let nl = after_open.find('\n').ok_or_else(|| {
                anyhow!("unexpected layout: no line break after app {app_id} block")
            })?;
            if !after_open[..nl]
                .bytes()
                .all(|c| matches!(c, b' ' | b'\t' | b'\r'))
            {
                bail!("unexpected layout after app {app_id} block opening; refusing to edit");
            }
            let insert_at = *open + 1 + nl + 1;
            // indentation: same as the app key line, plus one tab
            let key_line_start = text[..app.key_start].rfind('\n').map_or(0, |p| p + 1);
            let indent = &text[key_line_start..app.key_start];
            if !indent.bytes().all(|c| c == b'\t' || c == b' ') {
                bail!("unexpected layout around app {app_id}; refusing to edit");
            }
            let line = format!("{indent}\t\"{LAUNCH_OPTIONS}\"\t\t\"{}\"{eol}", escape(v));
            format!("{}{}{}", &text[..insert_at], line, &text[insert_at..])
        }
        (Some(_), _) => bail!("LaunchOptions is a block, expected a value"),
    };

    // verify: parses, and holds exactly the value we meant to write
    let check =
        get_launch_options(&out, app_id).context("edited file does not parse (nothing written)")?;
    if check.as_deref() != value {
        bail!("edited file reads back a different value (nothing written)");
    }
    Ok(out)
}

/// A string value directly under a path of keys, e.g. `libraryfolders/0/path`.
/// Used for `libraryfolders.vdf` and `loginusers.vdf` (read-only).
pub fn read_tree(text: &str) -> Result<Tree> {
    fn conv(nodes: &[Node]) -> Vec<(String, Tree)> {
        nodes
            .iter()
            .map(|n| {
                let t = match &n.kind {
                    Kind::Value { value, .. } => Tree::Value(value.clone()),
                    Kind::Object { children, .. } => Tree::Object(conv(children)),
                };
                (n.key.clone(), t)
            })
            .collect()
    }
    Ok(Tree::Object(conv(&parse(text)?)))
}

/// Read-only owned tree (for small files).
#[derive(Debug, Clone)]
pub enum Tree {
    Value(String),
    Object(Vec<(String, Tree)>),
}

impl Tree {
    pub fn get(&self, key: &str) -> Option<&Tree> {
        match self {
            Tree::Object(c) => c
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            Tree::Value(_) => None,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Tree::Value(v) => Some(v),
            Tree::Object(_) => None,
        }
    }

    pub fn entries(&self) -> &[(String, Tree)] {
        match self {
            Tree::Object(c) => c,
            Tree::Value(_) => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LF: &str = include_str!("../tests/fixtures/localconfig_lf.vdf");
    const LF_WITH_OPTS: &str = include_str!("../tests/fixtures/localconfig_with_options.vdf");
    const CRLF: &str = include_str!("../tests/fixtures/localconfig_crlf.vdf");
    const APP: &str = "438100";
    const URL: &str = "vrchat://launch?id=wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden(usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469)~region(eu)";

    #[test]
    fn reads_missing_and_present_options() {
        assert_eq!(get_launch_options(LF, APP).unwrap(), None);
        assert_eq!(
            get_launch_options(LF_WITH_OPTS, APP).unwrap().as_deref(),
            Some("--enable-sdk-log-levels")
        );
        // other apps' options are not confused with ours
        assert_eq!(
            get_launch_options(LF, "10").unwrap().as_deref(),
            Some("-novid \"quoted\" C:\\path")
        );
    }

    #[test]
    fn insert_then_remove_is_byte_identical() {
        for (name, text) in [("lf", LF), ("crlf", CRLF)] {
            let edited = set_launch_options(text, APP, Some(URL)).unwrap();
            assert_ne!(edited, text, "{name}");
            assert_eq!(
                get_launch_options(&edited, APP).unwrap().as_deref(),
                Some(URL),
                "{name}"
            );
            // only one line added
            assert_eq!(edited.lines().count(), text.lines().count() + 1, "{name}");
            if name == "crlf" {
                assert!(
                    !edited.replace("\r\n", "").contains('\n'),
                    "mixed line endings"
                );
            } else {
                assert!(!edited.contains('\r'));
            }
            let restored = set_launch_options(&edited, APP, None).unwrap();
            assert_eq!(restored, text, "{name}: round trip must be byte-identical");
        }
    }

    #[test]
    fn replace_then_restore_is_byte_identical() {
        let original = get_launch_options(LF_WITH_OPTS, APP).unwrap().unwrap();
        let ours = format!("{URL} {original}");
        let edited = set_launch_options(LF_WITH_OPTS, APP, Some(&ours)).unwrap();
        assert_eq!(
            get_launch_options(&edited, APP).unwrap().as_deref(),
            Some(ours.as_str())
        );
        assert_eq!(edited.len(), LF_WITH_OPTS.len() + URL.len() + 1);
        let restored = set_launch_options(&edited, APP, Some(&original)).unwrap();
        assert_eq!(restored, LF_WITH_OPTS);
    }

    #[test]
    fn setting_same_value_changes_nothing() {
        let v = get_launch_options(LF, "10").unwrap();
        assert_eq!(set_launch_options(LF, "10", v.as_deref()).unwrap(), LF);
        assert_eq!(set_launch_options(LF, APP, None).unwrap(), LF);
    }

    #[test]
    fn escapes_quotes_and_backslashes() {
        let v = "say \"hi\" C:\\x";
        let edited = set_launch_options(LF, APP, Some(v)).unwrap();
        assert!(edited.contains(r#""say \"hi\" C:\\x""#));
        assert_eq!(
            get_launch_options(&edited, APP).unwrap().as_deref(),
            Some(v)
        );
    }

    #[test]
    fn aborts_on_broken_files() {
        let broken = [
            "",
            "\"UserLocalConfigStore\"\n{\n",
            "\"UserLocalConfigStore\"\n{\n}\n}\n",
            "\"UserLocalConfigStore\"\n{\n\t\"Software\"\t\"x\n}\n",
            &LF[..LF.len() / 2],
        ];
        for b in broken {
            assert!(set_launch_options(b, APP, Some(URL)).is_err(), "{b:?}");
        }
        // app missing
        assert!(set_launch_options(LF, "999999", Some(URL)).is_err());
        // duplicate app block -> refuse to guess
        let dup = LF.replacen("\"10\"", "\"438100\"", 1);
        assert!(set_launch_options(&dup, APP, Some(URL)).is_err());
    }

    #[test]
    fn tree_reader() {
        let t = read_tree(include_str!("../tests/fixtures/libraryfolders.vdf")).unwrap();
        let lf = t.get("libraryfolders").unwrap();
        let paths: Vec<_> = lf
            .entries()
            .iter()
            .filter_map(|(_, v)| v.get("path")?.str())
            .collect();
        assert_eq!(
            paths,
            ["C:\\Program Files (x86)\\Steam", "D:\\SteamLibrary"]
        );
    }
}
