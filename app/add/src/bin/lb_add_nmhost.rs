use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use lb_add_lib::{
    check_source, default_data_dir, disable_error_dialogs, md5_hex, read_len_prefixed_frame,
    resolve_container_path, sanitize_rel_path, seal_and_store_drop, write_len_prefixed_frame,
    GivenBlock, SealStoreOutcome,
};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const MAX_FRAME: usize = 16 * 1024 * 1024; // 16 MiB
const MAX_UPLOAD: usize = 512 * 1024 * 1024; // 512 MiB total in RAM

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum NmRequest {
    Ping,
    Begin {
        rel: String,
        #[serde(default)]
        size: Option<u64>,
        #[serde(default)]
        given: Option<serde_json::Value>,
        #[serde(default)]
        container: Option<String>,
    },
    Chunk {
        id: String,
        data: String,
    },
    End {
        id: String,
        #[serde(default)]
        md5: Option<String>,
    },
    Abort {
        id: String,
    },
}

struct UploadSession {
    rel: String,
    given: Option<GivenBlock>,
    container_path: PathBuf,
    buf: Zeroizing<Vec<u8>>,
}

fn send_reply<W: io::Write>(out: &mut W, val: &serde_json::Value) {
    if let Ok(bytes) = serde_json::to_vec(val) {
        let _ = write_len_prefixed_frame(out, &bytes);
    }
}

fn total_buffered_bytes(sessions: &HashMap<String, UploadSession>) -> usize {
    sessions.values().map(|s| s.buf.len()).sum()
}

fn main() {
    disable_error_dialogs();

    let data_dir = default_data_dir();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut sessions: HashMap<String, UploadSession> = HashMap::new();

    loop {
        let frame = match read_len_prefixed_frame(&mut stdin, MAX_FRAME) {
            Ok(Some(f)) => f,
            Ok(None) => break, // Clean EOF
            Err(e) => {
                let code = if e.kind() == io::ErrorKind::InvalidData {
                    "frame_too_large"
                } else {
                    "frame_read_error"
                };
                send_reply(&mut stdout, &serde_json::json!({"ok": false, "error": code}));
                break;
            }
        };

        let parsed: Result<NmRequest, _> = serde_json::from_slice(&frame);
        drop(frame); // Zeroizing drops & scrubs raw frame bytes immediately

        let req = match parsed {
            Ok(r) => r,
            Err(_) => {
                send_reply(
                    &mut stdout,
                    &serde_json::json!({"ok": false, "error": "invalid_request"}),
                );
                continue;
            }
        };

        match req {
            NmRequest::Ping => {
                send_reply(&mut stdout, &serde_json::json!({"ok": true}));
            }
            NmRequest::Begin {
                rel,
                size,
                given,
                container,
            } => {
                if let Some(sz) = size {
                    if sz as usize > MAX_UPLOAD {
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": false, "error": "upload_too_large"}),
                        );
                        continue;
                    }
                }

                let checked_given = match given {
                    Some(v) if !v.is_null() => match check_source(&v) {
                        Ok(g) => Some(g),
                        Err(err) => {
                            send_reply(
                                &mut stdout,
                                &serde_json::json!({"ok": false, "error": format!("invalid_source: {err}")}),
                            );
                            continue;
                        }
                    },
                    _ => None,
                };

                if sessions.len() >= 32 {
                    send_reply(
                        &mut stdout,
                        &serde_json::json!({"ok": false, "error": "too_many_open_sessions"}),
                    );
                    continue;
                }
                let container_opt = container
                    .as_deref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                if let Some(c) = container_opt {
                    if c.starts_with("\\\\") || c.starts_with("//") {
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": false, "error": "invalid_container_path"}),
                        );
                        continue;
                    }
                }
                let container_path = match resolve_container_path(container_opt.map(Path::new), &data_dir) {
                    Ok(p) => p,
                    Err(e) => {
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": false, "error": e}),
                        );
                        continue;
                    }
                };

                let clean_rel = sanitize_rel_path(&rel);
                let mut id_bytes = [0u8; 16];
                OsRng.fill_bytes(&mut id_bytes);
                let id = hex::encode(id_bytes);

                let init_cap = size
                    .map(|s| (s as usize).min(1024 * 1024))
                    .unwrap_or(0);
                sessions.insert(
                    id.clone(),
                    UploadSession {
                        rel: clean_rel,
                        given: checked_given,
                        container_path,
                        buf: Zeroizing::new(Vec::with_capacity(init_cap)),
                    },
                );

                send_reply(&mut stdout, &serde_json::json!({"ok": true, "id": id}));
            }
            NmRequest::Chunk { id, data } => {
                let b64 = Zeroizing::new(data);
                let decoded = match BASE64.decode(b64.as_bytes()) {
                    Ok(d) => Zeroizing::new(d),
                    Err(_) => {
                        drop(b64);
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": false, "error": "invalid_base64"}),
                        );
                        continue;
                    }
                };
                drop(b64);

                let cur_total = total_buffered_bytes(&sessions);
                let Some(sess) = sessions.get_mut(&id) else {
                    send_reply(
                        &mut stdout,
                        &serde_json::json!({"ok": false, "error": "unknown_upload_id"}),
                    );
                    continue;
                };

                let new_sess_len = sess.buf.len().saturating_add(decoded.len());
                let new_total = cur_total.saturating_add(decoded.len());
                if new_sess_len > MAX_UPLOAD || new_total > MAX_UPLOAD {
                    sessions.remove(&id); // Drops & zeroizes buffer immediately
                    send_reply(
                        &mut stdout,
                        &serde_json::json!({"ok": false, "error": "upload_too_large"}),
                    );
                    continue;
                }

                sess.buf.extend_from_slice(&decoded);
                let received = sess.buf.len();
                drop(decoded);

                send_reply(
                    &mut stdout,
                    &serde_json::json!({"ok": true, "received": received}),
                );
            }
            NmRequest::End { id, md5 } => {
                let Some(sess) = sessions.remove(&id) else {
                    send_reply(
                        &mut stdout,
                        &serde_json::json!({"ok": false, "error": "unknown_upload_id"}),
                    );
                    continue;
                };

                if let Some(expected_md5) = md5.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let actual = md5_hex(&sess.buf);
                    if !actual.eq_ignore_ascii_case(expected_md5) {
                        drop(sess); // Zeroizes buffer
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": false, "error": "md5_mismatch"}),
                        );
                        continue;
                    }
                }

                let res = seal_and_store_drop(
                    &sess.container_path,
                    &sess.rel,
                    &sess.buf,
                    sess.given.as_ref(),
                    &data_dir,
                );
                // Explicitly drop & zeroize upload buffer right after sealing
                drop(sess);

                match res {
                    Ok(SealStoreOutcome::Added { .. }) => {
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": true, "outcome": "added"}),
                        );
                    }
                    Ok(SealStoreOutcome::Duplicate) => {
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": true, "outcome": "duplicate"}),
                        );
                    }
                    Err(_) => {
                        // Never leak paths/filenames/hashes in error messages
                        send_reply(
                            &mut stdout,
                            &serde_json::json!({"ok": false, "error": "seal_failed"}),
                        );
                    }
                }
            }
            NmRequest::Abort { id } => {
                sessions.remove(&id);
                send_reply(&mut stdout, &serde_json::json!({"ok": true}));
            }
        }
    }

    // Drop & zeroize any unfinished sessions on exit
    sessions.clear();
}
