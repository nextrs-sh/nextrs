//! `nextrs start --load-env`: the project's `.env` files, loaded into the
//! `process.env` JavaScript sees as `next start` loads them.
//!
//! `next start` calls `loadEnvConfig` from `@next/env`, which reads
//! `.env.production.local`, `.env.local`, `.env.production` and `.env` from
//! the project directory, parses each with dotenv and expands `$NAME`
//! references with dotenv-expand. This module ports that code (Next.js
//! 16.4.x: dotenv's `LINE` expression and `parse`, dotenv-expand's
//! `_interpolate` and `expand`, and `processEnv`) so that the result is the
//! same, quirks included; `tests/fixtures/env-files` holds a corpus checked
//! against Node.js running Next's own module
//! (`scripts/env-files-corpus.mjs`).
//!
//! What `next start` takes from its process environment, NextRS takes from
//! the *explicit* environment: `NODE_ENV`, the variables passed with
//! `--js-env` and the Server Actions key. They win over the files, as the
//! process environment wins in Next.js. The rest of the host environment is
//! not read, as without `--load-env`: a variable the files define that is
//! also set on the host, but not passed with `--js-env`, gets the file's
//! value (`next start` would use the host's), and a `$NAME` reference to
//! such a variable expands without it. [`LoadedEnv`] names both cases so
//! that startup can warn.
//!
//! Files are checked before they are read: a file whose real path
//! (symbolic links resolved) lies outside the project, that is not a
//! regular file (a FIFO would block startup) or that is larger than 4 MiB
//! is refused with an error. A missing file is skipped, and so is a
//! directory, as `next start` skips them. Values are never logged; errors
//! name files and variables only.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::Read;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(crate) use crate::doctor::ENV_FILES;

/// Larger files are refused (doctor reads `.env` files up to the same size).
const MAX_FILE_BYTES: u64 = 4 << 20;
/// Expansion steps per value. Each step replaces one reference; a value
/// that refers to itself never stops growing, and Node.js gives up with a
/// stack overflow, which skips the file. Legitimate values need as many
/// steps as they have references.
const MAX_EXPANSION_STEPS: usize = 10_000;
/// Longest expanded value; beyond it the file is skipped, as above.
const MAX_VALUE_BYTES: usize = 16 << 20;
/// Bytes the expansion of one file may produce in all (each step rebuilds
/// a value); beyond it the file is skipped, as above. Legitimate files
/// produce a few times their own size.
const MAX_EXPANSION_BYTES: usize = 256 << 20;
/// Set by Next.js once it has loaded the files (and read by it to skip
/// loading them again).
const PROCESSED: &str = "__NEXT_PROCESSED_ENV";

/// The outcome of loading the project's env files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LoadedEnv {
    /// `process.env` as `next start` leaves it: the explicit environment,
    /// with the files' variables added.
    pub env: BTreeMap<String, String>,
    /// The files read, in precedence order (earlier ones win).
    pub files: Vec<&'static str>,
    /// Variables that came from the files.
    pub loaded: BTreeSet<String>,
    /// Variables a file defines that an explicit value overrides.
    pub overridden: BTreeSet<String>,
    /// Files skipped because a value could not be expanded (`next start`
    /// logs "Failed to load env" and skips them too), with the reason.
    pub failed: Vec<(&'static str, &'static str)>,
    /// Variables taken from a file that the host environment also sets
    /// (without `--js-env`): `next start` would have used the host's value.
    pub host_shadowed: BTreeSet<String>,
    /// `$NAME` references that only the host environment could have
    /// answered (without `--js-env`): `next start` would have substituted
    /// the host's value.
    pub host_references: BTreeSet<String>,
    /// `__NEXT_PROCESSED_ENV` was already set explicitly, so nothing was
    /// loaded (as in `next start`).
    pub already_processed: bool,
}

/// A file `--load-env` refuses to read.
#[derive(Debug, PartialEq, Eq)]
pub struct EnvFileError {
    pub file: PathBuf,
    pub reason: String,
}

impl fmt::Display for EnvFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "--load-env: {}: {}", self.file.display(), self.reason)
    }
}

impl std::error::Error for EnvFileError {}

/// Whether the host environment sets a variable: `None` if it does not,
/// `Some(non_empty)` if it does. Values are not needed.
pub type HostLookup<'a> = &'a dyn Fn(&str) -> Option<bool>;

/// The host's own environment, for [`load`].
pub fn host_environment(name: &str) -> Option<bool> {
    std::env::var_os(name).map(|value| !value.is_empty())
}

/// Reads and loads the project's env files (see the module documentation).
pub fn load(
    project_dir: &Path,
    explicit: &BTreeMap<String, String>,
    host: HostLookup<'_>,
) -> Result<LoadedEnv, EnvFileError> {
    let files = read_files(project_dir)?;
    Ok(process(&files, explicit, host))
}

/// The env files present in `project_dir`, in precedence order, with their
/// text (invalid UTF-8 replaced, as Node.js decodes it).
pub fn read_files(project_dir: &Path) -> Result<Vec<(&'static str, String)>, EnvFileError> {
    let error = |file: PathBuf, reason: String| EnvFileError { file, reason };
    let project = project_dir
        .canonicalize()
        .map_err(|e| error(project_dir.to_path_buf(), format!("project directory: {e}")))?;
    let too_large = format!("is larger than {} MiB", MAX_FILE_BYTES >> 20);
    let mut out = Vec::new();
    for name in ENV_FILES {
        let path = project.join(name);
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            // Missing, or a link to nothing: not there, for next start too.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(error(path, format!("cannot be read: {e}"))),
        };
        if meta.file_type().is_fifo() {
            return Err(error(
                path,
                "is a FIFO; NextRS reads env files only from regular files".into(),
            ));
        }
        // next start skips what is neither a file nor a FIFO (a directory
        // named `.env`, a device).
        if !meta.is_file() {
            continue;
        }
        let real = path
            .canonicalize()
            .map_err(|e| error(path.clone(), format!("cannot be resolved: {e}")))?;
        if !real.starts_with(&project) {
            return Err(error(
                path,
                "resolves outside the project directory (a symbolic link); NextRS loads env \
                 files only from inside the project: copy the file there, or pass its \
                 variables with --js-env NAME"
                    .into(),
            ));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(error(path, too_large));
        }
        // Open what was checked: no link followed at the last component, no
        // blocking open of a FIFO swapped in since, and the same file (the
        // inode the checks above saw) or nothing.
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&real)
            .map_err(|e| error(path.clone(), format!("cannot be read: {e}")))?;
        let opened = file
            .metadata()
            .map_err(|e| error(path.clone(), format!("cannot be read: {e}")))?;
        if !opened.is_file() || (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
            return Err(error(
                path,
                "changed while it was being read; NextRS reads env files only from regular \
                 files inside the project"
                    .into(),
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| error(path.clone(), format!("cannot be read: {e}")))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(error(path, too_large));
        }
        out.push((name, String::from_utf8_lossy(&bytes).into_owned()));
    }
    Ok(out)
}

/// `@next/env`'s `processEnv`, with `explicit` as the process environment
/// it starts from.
pub fn process(
    files: &[(&'static str, String)],
    explicit: &BTreeMap<String, String>,
    host: HostLookup<'_>,
) -> LoadedEnv {
    let mut out = LoadedEnv {
        env: explicit.clone(),
        files: files.iter().map(|(name, _)| *name).collect(),
        ..LoadedEnv::default()
    };
    if explicit.get(PROCESSED).is_some_and(|v| !v.is_empty()) {
        out.already_processed = true;
        out.files.clear();
        return out;
    }
    if files.is_empty() {
        return out;
    }
    // `process.env`, which dotenv-expand reads and writes as it goes.
    let mut env: HashMap<String, String> = explicit
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    env.insert(PROCESSED.to_owned(), "true".to_owned());
    // The variables taken from the files (`parsedEnv`): the first file that
    // defines a name wins, and nothing the process already had.
    let mut taken = JsObject::default();
    for (name, contents) in files {
        let parsed = parse(contents);
        let mut references = BTreeSet::new();
        let mut budget = MAX_EXPANSION_BYTES;
        match expand(parsed, &mut env, &mut references, &mut budget) {
            Ok(expanded) => {
                for (key, value) in expanded.entries_in_js_order() {
                    if explicit.contains_key(key) {
                        out.overridden.insert(key.to_owned());
                    }
                    if !taken.defined(key)
                        && !explicit.contains_key(key)
                        && !is_prototype_member(key)
                    {
                        taken.set(key.to_owned(), value.to_owned());
                    }
                }
                out.host_references.extend(
                    references
                        .into_iter()
                        .filter(|name| !explicit.contains_key(name) && host(name).is_some()),
                );
            }
            Err(reason) => out.failed.push((name, reason)),
        }
    }
    out.env = env.into_iter().collect();
    for (key, value) in taken.entries {
        if host(&key).is_some() {
            out.host_shadowed.insert(key.clone());
        }
        out.loaded.insert(key.clone());
        out.env.insert(key, value);
    }
    // A reference to a variable a file defines is reported once, as
    // shadowed.
    out.host_references
        .retain(|name| !out.loaded.contains(name));
    out
}

/// A JavaScript object's own string-keyed properties: insertion order,
/// except that array-index keys come first in ascending order (the order
/// `for…in` and `Object.keys` visit them).
#[derive(Debug, Default, Clone)]
struct JsObject {
    entries: Vec<(String, String)>,
    index: HashMap<String, usize>,
}

impl JsObject {
    fn set(&mut self, key: String, value: String) {
        match self.index.get(&key) {
            Some(&at) => self.entries[at].1 = value,
            None => {
                self.index.insert(key.clone(), self.entries.len());
                self.entries.push((key, value));
            }
        }
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.index.get(key).map(|&at| self.entries[at].1.as_str())
    }

    /// `typeof object[key] !== "undefined"`: own, or inherited from
    /// `Object.prototype`.
    fn defined(&self, key: &str) -> bool {
        self.index.contains_key(key) || is_prototype_member(key)
    }

    fn entries_in_js_order(&self) -> Vec<(&str, &str)> {
        let mut indices: Vec<(u32, &str, &str)> = Vec::new();
        let mut others = Vec::new();
        for (key, value) in &self.entries {
            match array_index(key) {
                Some(n) => indices.push((n, key, value)),
                None => others.push((key.as_str(), value.as_str())),
            }
        }
        indices.sort_by_key(|(n, _, _)| *n);
        indices
            .into_iter()
            .map(|(_, k, v)| (k, v))
            .chain(others)
            .collect()
    }
}

/// `key` as an ECMAScript array index (a canonical integer below 2³²−1).
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>().ok().filter(|n| *n != u32::MAX)
}

/// Members of `Object.prototype`, which every lookup on a plain object (and
/// on `process.env`) finds when the object has no such own property.
const PROTOTYPE_MEMBERS: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];

fn is_prototype_member(key: &str) -> bool {
    PROTOTYPE_MEMBERS.contains(&key)
}

/// JavaScript's `\s` (and the characters `String.prototype.trim` removes).
const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]";

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// dotenv's `LINE` expression:
///
/// ```text
/// /(?:^|^)\s*(?:export\s+)?([\w.-]+)(?:\s*=\s*?|:\s+?)(\s*'(?:\\'|[^'])*'|\s*"(?:\\"|[^"])*"|\s*`(?:\\`|[^`])*`|[^#\r\n]+)?\s*(?:#.*)?(?:$|$)/mg
/// ```
///
/// with JavaScript's `\s`, `\w` and `.` spelled out. One difference
/// remains: JavaScript's `^` and `$` (multiline) also treat U+2028 and
/// U+2029 as line ends, which this does not.
static LINE: LazyLock<regex::Regex> = LazyLock::new(|| {
    let s = JS_SPACE;
    let pattern = format!(
        r#"(?m)^{s}*(?:export{s}+)?([A-Za-z0-9_.\-]+)(?:{s}*={s}*?|:{s}+?)({s}*'(?:\\'|[^'])*'|{s}*"(?:\\"|[^"])*"|{s}*`(?:\\`|[^`])*`|[^#\r\n]+)?{s}*(?:#[^\n\r\u{{2028}}\u{{2029}}]*)?$"#
    );
    regex::Regex::new(&pattern).expect("the dotenv LINE expression compiles")
});

/// dotenv's `parse`.
fn parse(contents: &str) -> JsObject {
    let text = contents.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = JsObject::default();
    let mut at = 0;
    while let Some(captures) = LINE.captures_at(&text, at) {
        let whole = captures.get(0).expect("group 0");
        at = whole.end();
        let key = &captures[1];
        let raw = captures.get(2).map_or("", |m| m.as_str());
        let mut value = raw.trim_matches(is_js_space).to_owned();
        let first = value.chars().next();
        // `value.replace(/^(['"`])([\s\S]*)\1$/gm, "$2")`: the value is a
        // quoted string here (first and last characters the same quote), or
        // one line.
        if let Some(quote) = first.filter(|c| matches!(c, '\'' | '"' | '`'))
            && value.len() >= 2
            && value.ends_with(quote)
        {
            value = value[1..value.len() - 1].to_owned();
        }
        if first == Some('"') {
            value = value.replace("\\n", "\n").replace("\\r", "\r");
        }
        // `object.__proto__ = string` is ignored in JavaScript.
        if key != "__proto__" {
            out.set(key.to_owned(), value);
        }
    }
    out
}

/// dotenv-expand's `expand`, with `env` as `process.env`. Returns the
/// expanded variables and writes them into `env`; on failure (a value that
/// cannot be expanded), writes nothing.
fn expand(
    mut parsed: JsObject,
    env: &mut HashMap<String, String>,
    references: &mut BTreeSet<String>,
    budget: &mut usize,
) -> Result<JsObject, &'static str> {
    let keys: Vec<String> = parsed
        .entries_in_js_order()
        .into_iter()
        .map(|(k, _)| k.to_owned())
        .collect();
    for key in &keys {
        let start = match env.get(key) {
            Some(value) => value.clone(),
            None => parsed.get(key).unwrap_or_default().to_owned(),
        };
        let expanded = interpolate(start, env, &parsed, references, budget)?;
        parsed.set(key.clone(), expanded.replace("\\$", "$"));
    }
    for key in &keys {
        env.insert(key.clone(), parsed.get(key).unwrap_or_default().to_owned());
    }
    Ok(parsed)
}

/// dotenv-expand's `_interpolate`: replaces the last unescaped `$NAME`,
/// `${NAME}` or `${NAME:-default}` reference, again and again. The
/// replacement is the process's value, else the default, else the file's
/// own value, else nothing (each only when not empty). As in the original,
/// the text replaced is the first occurrence of the reference's text, and
/// `$` patterns in the replacement are interpreted (`String.replace`).
///
/// One difference: a reference to a name neither defines that is a member
/// of `Object.prototype` (`$constructor`, `$toString`, …) expands to
/// nothing here, where dotenv-expand finds the inherited function and
/// `String.replace` calls it (an error for some, which skips the file).
fn interpolate(
    mut value: String,
    env: &HashMap<String, String>,
    parsed: &JsObject,
    references: &mut BTreeSet<String>,
    budget: &mut usize,
) -> Result<String, &'static str> {
    for _ in 0..MAX_EXPANSION_STEPS {
        let Some(dollar) = last_unescaped_dollar(&value) else {
            return Ok(value);
        };
        let Some((whole, name, default)) = reference(&value[dollar..]) else {
            return Ok(value);
        };
        let non_empty = |found: Option<String>| found.filter(|v| !v.is_empty());
        let from_env = non_empty(env.get(name).cloned());
        if !env.contains_key(name) {
            references.insert(name.to_owned());
        }
        let replacement = from_env
            .or_else(|| default.filter(|d| !d.is_empty()).map(str::to_owned))
            .or_else(|| non_empty(parsed.get(name).map(str::to_owned)))
            .unwrap_or_default();
        let whole = whole.to_owned();
        let at = value
            .find(&whole)
            .expect("the reference occurs in the value");
        // The rest of the value stays; the substitution may add at most
        // what keeps the value under its limit.
        let kept = value.len() - whole.len();
        let room = MAX_VALUE_BYTES.saturating_sub(kept);
        let Some(substituted) = substitution(&replacement, &value, at, whole.len(), room) else {
            return Err("a value grows without bound (a reference to itself?)");
        };
        value = format!(
            "{}{substituted}{}",
            &value[..at],
            &value[at + whole.len()..]
        );
        *budget = budget
            .checked_sub(value.len())
            .ok_or("expanding the file's values takes too much work")?;
    }
    Err("a value refers to itself")
}

/// The byte offset of the last `$` not preceded by a backslash
/// (`/(?!(?<=\\))\$/g`).
fn last_unescaped_dollar(value: &str) -> Option<usize> {
    let bytes = value.as_bytes();
    (0..bytes.len())
        .rev()
        .find(|&i| bytes[i] == b'$' && (i == 0 || bytes[i - 1] != b'\\'))
}

/// `/((?!(?<=\\))\${?([\w]+)(?::-([^}\\]*))?}?)/` at the start of `text`
/// (which starts with an unescaped `$`): the reference's text, its name and
/// its default.
fn reference(text: &str) -> Option<(&str, &str, Option<&str>)> {
    let bytes = text.as_bytes();
    let mut i = 1;
    if bytes.get(i) == Some(&b'{') {
        i += 1;
    }
    let name_start = i;
    while bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        i += 1;
    }
    if i == name_start {
        return None;
    }
    let name = &text[name_start..i];
    let mut default = None;
    if text[i..].starts_with(":-") {
        let start = i + 2;
        let len = text[start..]
            .find(['}', '\\'])
            .unwrap_or(text.len() - start);
        default = Some(&text[start..start + len]);
        i = start + len;
    }
    if bytes.get(i) == Some(&b'}') {
        i += 1;
    }
    Some((&text[..i], name, default))
}

/// ECMAScript's GetSubstitution for a string pattern (no capture groups):
/// `$$`, `$&`, `` $` `` and `$'` are replaced; everything else is literal.
/// `None` once the result would exceed `limit` bytes (`` $` `` and `$'`
/// copy parts of the subject, so a short replacement can be huge).
fn substitution(
    replacement: &str,
    subject: &str,
    position: usize,
    matched_len: usize,
    limit: usize,
) -> Option<String> {
    let mut out = String::with_capacity(replacement.len().min(limit));
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        if out.len() > limit {
            return None;
        }
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('$') => {
                chars.next();
                out.push('$');
            }
            Some('&') => {
                chars.next();
                out.push_str(&subject[position..position + matched_len]);
            }
            Some('`') => {
                chars.next();
                out.push_str(&subject[..position]);
            }
            Some('\'') => {
                chars.next();
                out.push_str(&subject[position + matched_len..]);
            }
            _ => out.push('$'),
        }
    }
    (out.len() <= limit).then_some(out)
}

#[cfg(test)]
mod tests;
