use store::parse_query;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let input = args.join(" ");
    match parse_query(&input) {
        Ok(q) => {
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "include_tags": q.include_tags,
                    "exclude_tags": q.exclude_tags,
                    "rating": q.rating,
                    "media": q.media,
                    "kind": q.kind,
                    "include_folders": q.include_folders,
                    "exclude_folders": q.exclude_folders,
                    "order": q.order,
                })
            );
        }
        Err(e) => {
            println!(
                "{}",
                serde_json::json!({
                    "ok": false,
                    "error": e.to_string(),
                })
            );
        }
    }
}
