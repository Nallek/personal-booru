use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PAGE_SIZE: usize = 60;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum QueryError {
    #[error("empty negation token")]
    EmptyNegation,
    #[error("negated key:value is not allowed: {0}")]
    NegatedKey(String),
    #[error("unknown search key: {0}")]
    UnknownKey(String),
    #[error("invalid value for {key}: {value}")]
    InvalidValue { key: String, value: String },
    #[error("invalid tag token: {0}")]
    InvalidTag(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedQuery {
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub rating: Option<String>,
    pub media: Option<String>,
    pub kind: Option<String>,
    pub include_folders: Vec<String>,
    pub exclude_folders: Vec<String>,
    pub order: String,
    pub show_pages: bool,
}

impl Default for ParsedQuery {
    fn default() -> Self {
        Self {
            include_tags: Vec::new(),
            exclude_tags: Vec::new(),
            rating: None,
            media: None,
            kind: None,
            include_folders: Vec::new(),
            exclude_folders: Vec::new(),
            order: "date".into(),
            show_pages: false,
        }
    }
}

fn is_valid_tag(tag: &str) -> bool {
    if tag.is_empty() || tag.len() > 100 {
        return false;
    }
    if tag.starts_with('-') {
        return false;
    }
    tag.chars().all(|c| !c.is_whitespace() && !c.is_control())
}

fn is_known_search_key(key: &str) -> bool {
    matches!(key, "folder" | "rating" | "media" | "type" | "show" | "order")
}

fn push_unique(vec: &mut Vec<String>, val: String) {
    if !vec.contains(&val) {
        vec.push(val);
    }
}

fn tokenize_query(input: &str) -> Result<Vec<String>, QueryError> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
        } else if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if in_quotes {
        return Err(QueryError::InvalidTag("unclosed quote".into()));
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    Ok(tokens)
}

/// Parses a booru search query string into a canonical `ParsedQuery`.
/// Kept in 100% parity with `worker/lbtagger/query.py`.
pub fn parse_query(input: &str) -> Result<ParsedQuery, QueryError> {
    let mut q = ParsedQuery::default();
    let mut seen_order = false;

    for raw in tokenize_query(input)? {
        let (negated, token) = if let Some(rest) = raw.strip_prefix('-') {
            if rest.is_empty() {
                return Err(QueryError::EmptyNegation);
            }
            (true, rest)
        } else {
            (false, raw.as_str())
        };

        if let Some((key_raw, val_part)) = token.split_once(':') {
            let key = key_raw.to_ascii_lowercase();
            if is_known_search_key(&key) {
                let val_raw = if val_part.len() >= 2 && val_part.starts_with('"') && val_part.ends_with('"') {
                    &val_part[1..val_part.len() - 1]
                } else {
                    val_part
                };
                let val_lower = val_raw.to_ascii_lowercase();
                if val_raw.is_empty() {
                    return Err(QueryError::InvalidValue {
                        key,
                        value: String::new(),
                    });
                }
                match key.as_str() {
                    "folder" => {
                        if val_raw.len() > 64 {
                            return Err(QueryError::InvalidValue {
                                key,
                                value: val_raw.to_string(),
                            });
                        }
                        if negated {
                            push_unique(&mut q.exclude_folders, val_lower);
                        } else {
                            push_unique(&mut q.include_folders, val_lower);
                        }
                    }
                    "rating" => {
                        if negated {
                            return Err(QueryError::NegatedKey(raw.to_string()));
                        }
                        let norm = match val_lower.as_str() {
                            "g" | "general" | "safe" => "general",
                            "s" | "sensitive" => "sensitive",
                            "q" | "questionable" => "questionable",
                            "e" | "explicit" => "explicit",
                            _ => {
                                return Err(QueryError::InvalidValue {
                                    key,
                                    value: val_raw.to_string(),
                                })
                            }
                        };
                        q.rating = Some(norm.to_string());
                    }
                    "media" => {
                        if negated {
                            return Err(QueryError::NegatedKey(raw.to_string()));
                        }
                        let norm = match val_lower.as_str() {
                            "2d" => "2d",
                            "photo" => "photo",
                            "3d" => "3d",
                            _ => {
                                return Err(QueryError::InvalidValue {
                                    key,
                                    value: val_raw.to_string(),
                                })
                            }
                        };
                        q.media = Some(norm.to_string());
                    }
                    "type" => {
                        if negated {
                            return Err(QueryError::NegatedKey(raw.to_string()));
                        }
                        let norm = match val_lower.as_str() {
                            "image" => "image",
                            "video" => "video",
                            "bundle" | "game" | "app" => "bundle",
                            "manga" | "series" | "comic" => "manga",
                            "page" | "pages" => "page",
                            _ => {
                                return Err(QueryError::InvalidValue {
                                    key,
                                    value: val_raw.to_string(),
                                })
                            }
                        };
                        q.kind = Some(norm.to_string());
                    }
                    "show" => {
                        if negated {
                            return Err(QueryError::NegatedKey(raw.to_string()));
                        }
                        match val_lower.as_str() {
                            "pages" | "all" => q.show_pages = true,
                            _ => {
                                return Err(QueryError::InvalidValue {
                                    key,
                                    value: val_raw.to_string(),
                                })
                            }
                        }
                    }
                    "order" => {
                        if negated {
                            return Err(QueryError::NegatedKey(raw.to_string()));
                        }
                        let norm = match val_lower.as_str() {
                            "date" => "date",
                            "score" => "score",
                            "likes" => "likes",
                            _ => {
                                return Err(QueryError::InvalidValue {
                                    key,
                                    value: val_raw.to_string(),
                                })
                            }
                        };
                        if seen_order && q.order != norm {
                            // last wins consistently in both parsers
                        }
                        q.order = norm.to_string();
                        seen_order = true;
                    }
                    _ => unreachable!(),
                }
                continue;
            }
        }
        let tag = token.to_ascii_lowercase();
        if !is_valid_tag(&tag) {
            return Err(QueryError::InvalidTag(raw.to_string()));
        }
        if negated {
            push_unique(&mut q.exclude_tags, tag);
        } else {
            push_unique(&mut q.include_tags, tag);
        }
    }

    Ok(q)
}
