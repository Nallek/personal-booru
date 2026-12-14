use crate::error::{Result, VaultError};

/// Validates a `/`-separated relative container path.
/// Rejects empty paths, leading/trailing `/`, empty segments (`//`), `.` or `..`,
/// and any `\`, `:`, or NUL byte.
pub fn validate_path(path: &str) -> Result<Vec<&str>> {
    if path.is_empty() {
        return Err(VaultError::InvalidPath("empty path".into()));
    }
    if path.contains('\\') || path.contains(':') || path.contains('\0') {
        return Err(VaultError::InvalidPath(
            "path contains forbidden character (\\, :, or NUL)".into(),
        ));
    }
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." {
            return Err(VaultError::InvalidPath(format!(
                "invalid path segment in '{path}'"
            )));
        }
    }
    Ok(parts)
}

/// Case-insensitive lookup key for a validated path.
pub fn fold_key(path: &str) -> String {
    path.to_lowercase()
}

/// Returns parent path if the path has at least 2 segments.
pub fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(p, _)| p)
}

/// Returns all ancestor directory paths from outermost to innermost.
pub fn ancestor_dirs(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let mut out = Vec::new();
    for i in 1..parts.len() {
        out.push(parts[..i].join("/"));
    }
    out
}

/// Splits a file name (last path component) into `(stem, ext_with_dot)`.
/// A leading dot is NOT an extension (e.g., `.gitignore` -> `(".gitignore", "")`).
pub fn split_stem_ext(filename: &str) -> (&str, &str) {
    if let Some(dot_idx) = filename.rfind('.') {
        if dot_idx > 0 {
            return (&filename[..dot_idx], &filename[dot_idx..]);
        }
    }
    (filename, "")
}

/// Generates collision-avoiding candidate name `stem (n).ext` for `n >= 2`.
pub fn numbered_collision_path(path: &str, n: u32) -> String {
    match path.rsplit_once('/') {
        Some((dir, name)) => {
            let (stem, ext) = split_stem_ext(name);
            format!("{dir}/{stem} ({n}){ext}")
        }
        None => {
            let (stem, ext) = split_stem_ext(path);
            format!("{stem} ({n}){ext}")
        }
    }
}

/// Folds prefix components of `path` to match the stored case of any existing
/// directory or file parent prefix.
pub fn fold_prefix_case<I, S>(path: &str, existing_paths: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let parts = validate_path(path)?;
    if parts.len() <= 1 {
        return Ok(path.to_string());
    }

    // Collect every known directory prefix keyed by lowercase path.
    let mut known_prefixes = std::collections::HashMap::<String, String>::new();
    for existing in existing_paths {
        let ex = existing.as_ref();
        let ex_parts: Vec<&str> = ex.split('/').collect();
        for i in 1..=ex_parts.len() {
            let prefix = ex_parts[..i].join("/");
            known_prefixes.entry(fold_key(&prefix)).or_insert(prefix);
        }
    }

    // Find the deepest existing prefix matching parts[..i] for i in (1..parts.len()).rev()
    for i in (1..parts.len()).rev() {
        let candidate = parts[..i].join("/");
        if let Some(stored) = known_prefixes.get(&fold_key(&candidate)) {
            let rest = parts[i..].join("/");
            return Ok(format!("{stored}/{rest}"));
        }
    }
    Ok(path.to_string())
}
