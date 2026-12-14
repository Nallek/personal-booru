use std::collections::HashMap;

use crate::parsers::{FeedPost, Rating, SiteBadge};
use crate::query::SortOrder;
use crate::sites::find_site;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DedupKey {
    Md5(String),
    Sha512(String),
    SitePost(String, String),
}

fn dedup_key(post: &FeedPost) -> DedupKey {
    if let Some(md5) = post.md5.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return DedupKey::Md5(md5.to_ascii_lowercase());
    }
    if let Some(sha512) = post
        .sha512
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return DedupKey::Sha512(sha512.to_ascii_lowercase());
    }
    DedupKey::SitePost(post.site.clone(), post.post_id.clone())
}

fn ensure_self_badge(post: &mut FeedPost) {
    if post.sources.is_empty() {
        let icon_letter = find_site(&post.site).map(|s| s.icon_letter).unwrap_or('?');
        post.sources.push(SiteBadge {
            site_id: post.site.clone(),
            icon_letter,
            post_id: post.post_id.clone(),
            post_url: post.post_url.clone(),
        });
    }
}

fn merge_badges(target: &mut Vec<SiteBadge>, incoming: &[SiteBadge]) {
    for badge in incoming {
        if !target
            .iter()
            .any(|b| b.site_id == badge.site_id && b.post_id == badge.post_id)
        {
            target.push(badge.clone());
        }
    }
}

/// Interleaves posts from multiple feed sources ordered by `created_at` descending
/// (newest first), deduplicating cross-posted items by MD5 (or SHA-512 when present,
/// or `site:post_id` otherwise) and attaching every matching site badge onto the
/// merged tile.
///
/// When `sfw == true`, any post rated above `Rating::General` (including any merged
/// duplicate where at least one source rated it above `General`) is dropped.
pub fn merge_posts(pages_per_source: Vec<Vec<FeedPost>>, sfw: bool) -> Vec<FeedPost> {
    merge_posts_ordered(pages_per_source, sfw, None)
}

/// Merges posts across multiple sources with MD5/SHA-512 deduplication and optional unified `SortOrder`.
pub fn merge_posts_ordered(
    pages_per_source: Vec<Vec<FeedPost>>,
    sfw: bool,
    order: Option<SortOrder>,
) -> Vec<FeedPost> {
    let mut merged: Vec<FeedPost> = Vec::new();
    let mut index_by_key: HashMap<DedupKey, usize> = HashMap::new();

    for page in pages_per_source {
        for mut post in page {
            ensure_self_badge(&mut post);
            let key = dedup_key(&post);

            if let Some(&existing_idx) = index_by_key.get(&key) {
                let existing = &mut merged[existing_idx];
                merge_badges(&mut existing.sources, &post.sources);

                // Keep the most restrictive rating across sources so SFW filtering never leaks.
                if post.rating > existing.rating {
                    existing.rating = post.rating;
                }
                // Keep the newest timestamp across sources for chronological ordering.
                if post.created_at > existing.created_at {
                    existing.created_at = post.created_at;
                }
                // Fill in any missing metadata or richer categorized tags.
                if existing.md5.is_none() && post.md5.is_some() {
                    existing.md5 = post.md5.clone();
                }
                if existing.sha512.is_none() && post.sha512.is_some() {
                    existing.sha512 = post.sha512.clone();
                }
                if existing.width == 0 && post.width > 0 {
                    existing.width = post.width;
                    existing.height = post.height;
                }
                if existing.file_size == 0 && post.file_size > 0 {
                    existing.file_size = post.file_size;
                }
                if existing.file_ext.is_empty() && !post.file_ext.is_empty() {
                    existing.file_ext = post.file_ext.clone();
                }
                if existing.preview_url.is_empty() && !post.preview_url.is_empty() {
                    existing.preview_url = post.preview_url.clone();
                }
                if existing.sample_url.is_empty() && !post.sample_url.is_empty() {
                    existing.sample_url = post.sample_url.clone();
                }
                if existing.file_url.is_empty() && !post.file_url.is_empty() {
                    existing.file_url = post.file_url.clone();
                }
                if let Some(sc) = post.score {
                    existing.score = Some(existing.score.map_or(sc, |cur| cur.max(sc)));
                }
                if let Some(fv) = post.fav_count {
                    existing.fav_count = Some(existing.fav_count.map_or(fv, |cur| cur.max(fv)));
                }
                existing.tags.merge_from(&post.tags);
            } else {
                let idx = merged.len();
                index_by_key.insert(key, idx);
                merged.push(post);
            }
        }
    }

    if sfw {
        merged.retain(|p| p.rating == Rating::General);
    }

    match order {
        Some(SortOrder::ScoreDesc | SortOrder::Popular) => {
            if merged.iter().any(|p| p.score.is_some()) {
                merged.sort_by(|a, b| {
                    b.score
                        .unwrap_or(i64::MIN)
                        .cmp(&a.score.unwrap_or(i64::MIN))
                        .then_with(|| b.created_at.cmp(&a.created_at))
                });
                return merged;
            }
            return round_robin_by_source(merged);
        }
        Some(SortOrder::ScoreAsc) => {
            if merged.iter().any(|p| p.score.is_some()) {
                merged.sort_by(|a, b| {
                    a.score
                        .unwrap_or(i64::MAX)
                        .cmp(&b.score.unwrap_or(i64::MAX))
                        .then_with(|| a.created_at.cmp(&b.created_at))
                });
                return merged;
            }
            return round_robin_by_source(merged);
        }
        Some(SortOrder::FavsDesc) => {
            if merged.iter().any(|p| p.fav_count.is_some() || p.score.is_some()) {
                merged.sort_by(|a, b| {
                    b.fav_count
                        .or(b.score)
                        .unwrap_or(i64::MIN)
                        .cmp(&a.fav_count.or(a.score).unwrap_or(i64::MIN))
                        .then_with(|| b.created_at.cmp(&a.created_at))
                });
                return merged;
            }
            return round_robin_by_source(merged);
        }
        Some(SortOrder::Oldest) => {
            let has_untimestamped = merged.iter().any(|p| p.created_at == 0);
            let has_timestamped = merged.iter().any(|p| p.created_at > 0);
            if has_untimestamped && has_timestamped {
                return round_robin_by_source(merged);
            }
            merged.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.site.cmp(&b.site))
                    .then_with(|| a.post_id.cmp(&b.post_id))
            });
            return merged;
        }
        Some(SortOrder::Random) => {
            return round_robin_by_source(merged);
        }
        None | Some(SortOrder::Newest) => {}
    }

    let has_manga = merged.iter().any(|p| p.is_manga);
    let has_untimestamped = merged.iter().any(|p| p.created_at == 0);
    let has_timestamped = merged.iter().any(|p| p.created_at > 0);
    if has_manga || (has_untimestamped && has_timestamped) {
        return round_robin_by_source(merged);
    }

    merged.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.site.cmp(&b.site))
            .then_with(|| b.post_id.cmp(&a.post_id))
    });

    merged
}

fn round_robin_by_source(merged: Vec<FeedPost>) -> Vec<FeedPost> {
    let mut buckets: Vec<(String, std::collections::VecDeque<FeedPost>)> = Vec::new();
    for p in merged {
        if let Some((_, q)) = buckets.iter_mut().find(|(s, _)| *s == p.site) {
            q.push_back(p);
        } else {
            let mut q = std::collections::VecDeque::new();
            let s = p.site.clone();
            q.push_back(p);
            buckets.push((s, q));
        }
    }
    let mut interleaved = Vec::new();
    loop {
        let mut progressed = false;
        for (_, q) in &mut buckets {
            if let Some(p) = q.pop_front() {
                interleaved.push(p);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    interleaved
}
