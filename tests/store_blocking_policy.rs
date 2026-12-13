//! Policy test: an `async fn` in the API layer must not call the file store
//! directly when the call takes the writer lock or walks a collection.
//!
//! `Store` is `std::fs`; its writer lock polls a cross-process lock file with
//! `std::thread::sleep` for up to 5 s, and a listing is O(collection) or
//! O(days). Both belong on `spawn_blocking` (`store_blocking`), not on a Tokio
//! worker (#543). Bounded point reads (`get_*`) and the `root`/`clone`
//! accessors are allowed and stay inline.
//!
//! Escape hatch, for a reviewed exception:
//!
//! ```ignore
//! app.store.list_thing()?; // store-blocking: allowed — <reason>
//! ```

use std::fs;
use std::path::{Path, PathBuf};

const FORBIDDEN: &[&str] = &[
    "put_", "delete_", "update_", "create_", "ensure_", "mark_", "commit_", "remove_", "rename_",
    "reset_", "write_", "list_", "merged_", "has_", "find_",
];
const ALLOWED: &[&str] = &["root", "clone", "data_dir"];

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Byte ranges `[start, end)` of every `async fn` body in `text`.
fn async_bodies(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut bodies = Vec::new();
    let mut i = 0;
    while let Some(found) = text[i..].find("async fn ") {
        let start = i + found;
        let after = start + "async fn ".len();
        // The body starts at the first '{' that follows (signatures may span lines).
        let Some(open_rel) = text[after..].find('{') else {
            break;
        };
        let mut open = after + open_rel;
        // Reject a `where` clause between the signature and the body only if it
        // has no '{' at all; the first '{' is the body in rustfmt output.
        let mut depth = 0usize;
        let close = match scan_brace(bytes, &mut open, &mut depth) {
            Some(end) => end,
            None => break, // unterminated at EOF: nothing more to check
        };
        bodies.push((start, close));
        i = close;
    }
    bodies
}

/// Advance `i` to the next structural '{' or '}' and update `depth`.
/// Returns `Some(index)` when `depth` reaches 0 after a '}', else `None`.
fn scan_brace(bytes: &[u8], i: &mut usize, depth: &mut usize) -> Option<usize> {
    while *i < bytes.len() {
        match bytes[*i] {
            b'/' if bytes.get(*i + 1) == Some(&b'/') => {
                while *i < bytes.len() && bytes[*i] != b'\n' {
                    *i += 1;
                }
            }
            b'/' if bytes.get(*i + 1) == Some(&b'*') => {
                *i += 2;
                while *i + 1 < bytes.len() && !(bytes[*i] == b'*' && bytes[*i + 1] == b'/') {
                    *i += 1;
                }
                *i = (*i + 2).min(bytes.len());
            }
            b'"' => {
                *i += 1;
                while *i < bytes.len() {
                    match bytes[*i] {
                        b'\\' => *i += 2,
                        b'"' => {
                            *i += 1;
                            break;
                        }
                        _ => *i += 1,
                    }
                }
            }
            b'{' => {
                *depth += 1;
                *i += 1;
            }
            b'}' => {
                *depth -= 1;
                *i += 1;
                if *depth == 0 {
                    return Some(*i);
                }
            }
            _ => *i += 1,
        }
    }
    None
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `(method, byte offset)` for every direct `app.store.<method>(` in `body`.
fn direct_calls(region: &str) -> Vec<(String, usize)> {
    let bytes = region.as_bytes();
    let mut out = Vec::new();
    for recv in ["app", "state"] {
        let mut from = 0;
        while let Some(found) = region[from..].find(recv) {
            let at = from + found;
            let before_ok = at == 0 || !is_ident(bytes[at - 1]);
            let mut i = at + recv.len();
            if !before_ok || (i < bytes.len() && is_ident(bytes[i])) {
                from = at + recv.len();
                continue;
            }
            let skip_ws = |i: &mut usize| {
                while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
                    *i += 1;
                }
            };
            skip_ws(&mut i);
            if bytes.get(i) != Some(&b'.') {
                from = at + recv.len();
                continue;
            }
            i += 1;
            skip_ws(&mut i);
            if !region[i..].starts_with("store") {
                from = at + recv.len();
                continue;
            }
            i += "store".len();
            if i < bytes.len() && is_ident(bytes[i]) {
                from = at + recv.len();
                continue;
            }
            skip_ws(&mut i);
            if bytes.get(i) != Some(&b'.') {
                from = at + recv.len();
                continue;
            }
            i += 1;
            skip_ws(&mut i);
            let name_start = i;
            while i < bytes.len() && is_ident(bytes[i]) {
                i += 1;
            }
            let method = &region[name_start..i];
            skip_ws(&mut i);
            if !method.is_empty() && bytes.get(i) == Some(&b'(') {
                out.push((method.to_string(), at));
            }
            from = at + recv.len();
        }
    }
    out
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].bytes().filter(|b| *b == b'\n').count() + 1
}

fn allowed_method(method: &str) -> bool {
    ALLOWED.contains(&method) || !FORBIDDEN.iter().any(|p| method.starts_with(p))
}

/// Offences in one source text: `(line, method)`.
fn offences(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for (start, end) in async_bodies(text) {
        for (method, offset) in direct_calls(&text[start..end]) {
            if allowed_method(&method) {
                continue;
            }
            let line = line_of(text, start + offset);
            let this = lines.get(line - 1).copied().unwrap_or("");
            let prev = line
                .checked_sub(2)
                .and_then(|p| lines.get(p))
                .copied()
                .unwrap_or("");
            if this.contains("store-blocking: allowed") || prev.contains("store-blocking: allowed")
            {
                continue;
            }
            out.push((line, method));
        }
    }
    out
}

#[test]
fn checker_catches_direct_writes_and_listings() {
    let sample = r#"
async fn handler(app: AppState) -> Result<(), ()> {
    app.store.put_thing(&x)?;
    let _ = app
        .store
        .list_things()?;
    app.store.get_thing(id)?;            // bounded point read: allowed
    app.store.root();                    // accessor: allowed
    app.store.find_things()?;
    app.store.list_ok()?; // store-blocking: allowed — reviewed
    Ok(())
}
"#;
    let found: Vec<String> = offences(sample).into_iter().map(|(_, m)| m).collect();
    assert_eq!(found, vec!["put_thing", "list_things", "find_things"]);
}

#[test]
fn no_direct_store_writes_or_listings_in_async_handlers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api");
    let mut files = Vec::new();
    rs_files(&root, &mut files);
    assert!(
        !files.is_empty(),
        "no API sources found under {}",
        root.display()
    );

    let mut offences_all = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap_or_default();
        for (line, method) in offences(&text) {
            offences_all.push(format!("{}:{} {}", file.display(), line, method));
        }
    }
    assert!(
        offences_all.is_empty(),
        "direct blocking Store call(s) in an async fn; use store_blocking(...).await \
         (or annotate `// store-blocking: allowed — reason`):\n  {}",
        offences_all.join("\n  ")
    );
}
