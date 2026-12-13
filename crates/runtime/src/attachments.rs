//! `POST /api/attachments` (raw image upload) and `GET /api/attachments/{id}`.
//!
//! Uploads are validated by magic bytes (never the `Content-Type` header), normalized (bounded
//! size, EXIF orientation applied, metadata dropped; see `attachment_image`), written to
//! `<data_dir>/attachments/<id>` through a temp file + atomic rename, and recorded as orphans
//! until a turn claims them (`PostTurnBody::attachment_ids`).

use std::io::Write;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::api_http_errors::{ApiPath, api_error, store_error_response};
use crate::api_state::RuntimeApiState;
use crate::attachment_image::normalize_image;
use krewos_web::composer::{
    IMAGE_ATTACHMENT_MAX_BYTES, IMAGE_ATTACHMENT_MAX_COUNT, IMAGE_ATTACHMENT_MAX_TOTAL_BYTES,
};
pub use krewos_web::composer::{IMAGE_ATTACHMENT_MAX_DECODE_PX, IMAGE_ATTACHMENT_MAX_EDGE_PX};

/// Largest accepted image (5 MiB).
pub const ATTACHMENT_MAX_BYTES: usize = IMAGE_ATTACHMENT_MAX_BYTES as usize;

/// Body limit layered on the upload route itself: the image cap plus room for transport slack,
/// so oversize uploads are refused by our handler (JSON `image_too_large`), not by the limit.
pub const ATTACHMENT_ROUTE_BODY_LIMIT_BYTES: usize = ATTACHMENT_MAX_BYTES + 64 * 1024;

/// Max images claimed by one turn.
pub const MAX_ATTACHMENTS_PER_TURN: usize = IMAGE_ATTACHMENT_MAX_COUNT;

/// Orphans (never attached) older than this are purged (at startup, then every sweep).
pub const ORPHAN_ATTACHMENT_MAX_AGE_SECS: u64 = 24 * 60 * 60;

/// Cap concurrent image decode/re-encode tasks so parallel uploads cannot exhaust blocking workers.
static IMAGE_DECODE_SEMAPHORE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// Image formats accepted for upload, detected from their leading bytes.
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if bytes.starts_with(PNG) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Images of one message may weigh this much together (20 MiB): with base64, a request stays
/// under ~27 MB, within what the usual providers accept.
pub const MAX_ATTACHMENT_BYTES_PER_TURN: u64 = IMAGE_ATTACHMENT_MAX_TOTAL_BYTES;

/// How often the running server sweeps orphans (the startup sweep runs once more at boot).
pub const ORPHAN_ATTACHMENT_SWEEP_PERIOD: std::time::Duration =
    std::time::Duration::from_secs(60 * 60);

pub fn image_too_large() -> Response {
    api_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "image_too_large",
        format!("an image may weigh at most {ATTACHMENT_MAX_BYTES} bytes"),
    )
}

pub fn unsupported_image_type() -> Response {
    api_error(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_image_type",
        "only PNG, JPEG, GIF and WebP images are accepted",
    )
}

pub fn unreadable_image() -> Response {
    api_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "unreadable_image",
        format!(
            "the image cannot be decoded, or is wider or taller than {IMAGE_ATTACHMENT_MAX_DECODE_PX} px"
        ),
    )
}

pub fn too_many_attachments() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "too_many_attachments",
        format!("a message carries at most {MAX_ATTACHMENTS_PER_TURN} images"),
    )
}

pub fn attachments_too_large() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "attachments_too_large",
        format!(
            "the images of a message may weigh at most {MAX_ATTACHMENT_BYTES_PER_TURN} bytes together"
        ),
    )
}

pub fn unknown_attachment() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "unknown_attachment",
        "an attachment id is unknown, repeated, or already sent",
    )
}

pub fn attachment_in_use() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "attachment_in_use",
        "the image belongs to a sent message",
    )
}

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The OS refused randomness: an id must never fall back to something guessable, since knowing
/// an id is all `GET /api/attachments/{id}` asks for.
#[derive(Debug, thiserror::Error)]
#[error("no OS randomness for an attachment id: {0}")]
pub struct AttachmentIdError(getrandom::Error);

/// `att_<ulid>`: 48-bit millisecond timestamp + 80 random bits, Crockford base32 (26 chars).
pub fn new_attachment_id() -> Result<String, AttachmentIdError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        & 0xFFFF_FFFF_FFFF;
    let mut random = [0u8; 10];
    getrandom::getrandom(&mut random).map_err(AttachmentIdError)?;
    let mut value: u128 = (millis as u128) << 80;
    for (i, b) in random.iter().enumerate() {
        value |= (*b as u128) << (8 * (9 - i));
    }
    let mut chars = [0u8; 26];
    for (i, slot) in chars.iter_mut().enumerate() {
        let shift = 5 * (25 - i);
        *slot = CROCKFORD[((value >> shift) & 0x1F) as usize];
    }
    Ok(format!("att_{}", String::from_utf8_lossy(&chars)))
}

/// Accept only ids this server could have minted (also keeps them safe as file names).
pub fn attachment_id_is_well_formed(id: &str) -> bool {
    id.strip_prefix("att_")
        .is_some_and(|rest| rest.len() == 26 && rest.bytes().all(|b| CROCKFORD.contains(&b)))
}

fn write_atomically(dir: &std::path::Path, id: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp-{id}"));
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, dir.join(id))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn store_unavailable() -> Response {
    crate::api_http_errors::api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "service_unavailable",
        "sqlite store not configured",
    )
}

enum StoreUploadError {
    Unreadable(crate::attachment_image::NormalizeError),
    Write(std::io::Error),
}

/// `POST /api/attachments` — raw image bytes in, `201 {"id","mime","bytes"}` out.
///
/// The stored copy is normalized ([`normalize_image`]): its `mime` and `bytes` may differ from
/// the upload.
pub async fn post_attachment(
    State(state): State<RuntimeApiState>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return image_too_large();
        }
        Err(rejection) => {
            return crate::api_http_errors::api_error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                rejection.body_text(),
            );
        }
    };
    if body.len() > ATTACHMENT_MAX_BYTES {
        return image_too_large();
    }
    let Some(mime) = sniff_image_mime(&body) else {
        return unsupported_image_type();
    };
    if !state.has_sqlite_store() {
        return store_unavailable();
    }
    let dir = match state.call_store(|store| Ok(store.attachments_dir())).await {
        Ok(dir) => dir,
        Err(error) => return store_error_response(error),
    };
    let id = match new_attachment_id() {
        Ok(id) => id,
        Err(err) => {
            tracing::error!(error = %err, "attachment id generation failed");
            return crate::api_http_errors::internal_api_error("attachment id generation failed");
        }
    };
    let _decode_permit = match IMAGE_DECODE_SEMAPHORE.acquire().await {
        Ok(permit) => permit,
        Err(_) => {
            return crate::api_http_errors::internal_api_error("image decode limiter closed");
        }
    };
    let write = {
        let dir = dir.clone();
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            let image = normalize_image(mime, &body).map_err(StoreUploadError::Unreadable)?;
            write_atomically(&dir, &id, &image.bytes).map_err(StoreUploadError::Write)?;
            Ok::<_, StoreUploadError>((image.mime, image.bytes.len() as u64))
        })
        .await
    };
    let (mime, bytes) = match write {
        Ok(Ok(stored)) => stored,
        Ok(Err(StoreUploadError::Unreadable(err))) => {
            tracing::info!(error = %err, "attachment refused");
            return unreadable_image();
        }
        Ok(Err(StoreUploadError::Write(err))) => {
            tracing::warn!(error = %err, "attachment write failed");
            return crate::api_http_errors::internal_api_error("attachment write failed");
        }
        Err(err) => {
            return crate::api_http_errors::internal_api_error(format!(
                "attachment write task failed: {err}"
            ));
        }
    };
    let insert_id = id.clone();
    let inserted = state
        .call_store(move |store| store.insert_attachment(&insert_id, mime, bytes))
        .await;
    match inserted {
        Ok(row) => (
            StatusCode::CREATED,
            Json(json!({ "id": row.id, "mime": row.mime, "bytes": row.bytes })),
        )
            .into_response(),
        Err(err) => {
            let _ = tokio::fs::remove_file(dir.join(&id)).await;
            store_error_response(err)
        }
    }
}

/// `GET /api/attachments/{id}` — stored bytes with their sniffed type, immutable caching.
pub async fn get_attachment(
    State(state): State<RuntimeApiState>,
    ApiPath(id): ApiPath<String>,
) -> Response {
    if !attachment_id_is_well_formed(&id) {
        return crate::api_http_errors::api_not_found("attachment not found");
    }
    if !state.has_sqlite_store() {
        return store_unavailable();
    }
    let lookup_id = id.clone();
    let (row, path) = match state
        .call_store(move |store| {
            Ok((
                store.get_attachment(&lookup_id)?,
                store.attachment_file_path(&lookup_id),
            ))
        })
        .await
    {
        Ok(value) => value,
        Err(error) => return store_error_response(error),
    };
    let Some(row) = row else {
        return crate::api_http_errors::api_not_found("attachment not found");
    };
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return crate::api_http_errors::api_not_found("attachment not found");
        }
        Err(err) => {
            tracing::warn!(error = %err, id = %id, "attachment read failed");
            return crate::api_http_errors::internal_api_error("attachment read failed");
        }
    };
    let content_type = HeaderValue::from_str(&row.mime)
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    response
}

/// `DELETE /api/attachments/{id}` — take back an upload no message has claimed yet (`204`);
/// a sent image is `409 attachment_in_use`, an unknown one `404`.
pub async fn delete_attachment(
    State(state): State<RuntimeApiState>,
    ApiPath(id): ApiPath<String>,
) -> Response {
    if !attachment_id_is_well_formed(&id) {
        return crate::api_http_errors::api_not_found("attachment not found");
    }
    if !state.has_sqlite_store() {
        return store_unavailable();
    }
    let deleted = state
        .call_store(move |store| store.delete_orphan_attachment(&id))
        .await;
    match deleted {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => store_error_response(err),
    }
}

/// Sweep orphans every `period` while the server runs (the startup sweep only covers boot).
pub fn spawn_orphan_attachment_purger(
    state: RuntimeApiState,
    period: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    use crate::supervision::{SupervisedWorkerKind, spawn_supervised_worker};
    spawn_supervised_worker(
        state,
        SupervisedWorkerKind::AttachmentPurger,
        move |state| async move {
            let mut ticks = tokio::time::interval(period);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticks.tick().await; // the first tick is immediate; boot already swept
            while !state.is_shutting_down() {
                tokio::select! {
                    _ = state.lifecycle().wait_for_shutdown() => break,
                    _ = ticks.tick() => {}
                }
                if !state.has_sqlite_store() || state.is_shutting_down() {
                    return;
                }
                let swept = state
                    .call_store(|store| {
                        store.purge_orphan_attachments(ORPHAN_ATTACHMENT_MAX_AGE_SECS)
                    })
                    .await;
                match swept {
                    Ok(report) if report.rows + report.stray_files > 0 => tracing::info!(
                        rows = report.rows,
                        stray_files = report.stray_files,
                        "purged orphan attachments"
                    ),
                    Ok(_) => {}
                    Err(err) => tracing::warn!(error = %err, "orphan attachment purge failed"),
                }
            }
        },
        |_state| async {},
    )
}

/// Read the bytes of every inline image into a `data:` URL (async, off the runtime threads).
/// A missing or unreadable file is dropped with a warning: the turn goes on text-only, it never
/// fails. Only inline images (the last human user message) are read; history is never touched.
pub async fn hydrate_inline_images(
    messages: &mut [crate::openai_compat::ChatCompletionMessage],
    dir: &std::path::Path,
) {
    hydrate_inline_images_with(messages, dir, tokio::fs::read).await;
}

/// [`hydrate_inline_images`] with an injectable reader (tests count file reads).
pub async fn hydrate_inline_images_with<F, Fut>(
    messages: &mut [crate::openai_compat::ChatCompletionMessage],
    dir: &std::path::Path,
    mut read: F,
) where
    F: FnMut(std::path::PathBuf) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<u8>>>,
{
    use base64::Engine as _;
    for message in messages.iter_mut() {
        for image in message.images.iter_mut().filter(|image| image.inline) {
            if !attachment_id_is_well_formed(&image.id) {
                continue;
            }
            match read(dir.join(&image.id)).await {
                Ok(bytes) => {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                    image.data_url = Some(format!("data:{};base64,{encoded}", image.mime).into());
                }
                Err(err) => {
                    tracing::warn!(
                        attachment_id = %image.id,
                        error = %err,
                        "attachment file missing, sending the turn without this image"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_ulid_shaped_and_unique() {
        let a = new_attachment_id().expect("os randomness");
        let b = new_attachment_id().expect("os randomness");
        assert!(attachment_id_is_well_formed(&a), "{a}");
        assert_ne!(a, b);
        assert!(!attachment_id_is_well_formed("att_../../etc/passwd"));
    }

    #[test]
    fn sniff_requires_full_signatures() {
        assert_eq!(
            sniff_image_mime(b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png")
        );
        assert_eq!(sniff_image_mime(b"\x89PNG\r\n"), None);
        assert_eq!(sniff_image_mime(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(sniff_image_mime(b"GIF87a.."), Some("image/gif"));
        assert_eq!(sniff_image_mime(b"GIF89a.."), Some("image/gif"));
        assert_eq!(sniff_image_mime(b"GIF88a.."), None);
        assert_eq!(
            sniff_image_mime(b"RIFF\0\0\0\0WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(sniff_image_mime(b"RIFF\0\0\0\0WAVEfmt "), None);
        assert_eq!(sniff_image_mime(b"RIFF\0\0\0\0AVI LIST"), None);
        assert_eq!(sniff_image_mime(b"<svg xmlns="), None);
    }
    #[tokio::test]
    async fn only_the_last_user_message_files_are_read() {
        use crate::compile_turn_messages::{CompileTurnInput, CurrentTurnInput, compile_turn};
        use crate::store::{AttachmentRef, Message, MessageRole};
        use std::collections::HashMap;
        let row = |id: &str, role, body: &str, at: &str| Message {
            id: id.into(),
            thread_id: "t1".into(),
            role,
            body: body.into(),
            created_at: at.into(),
            agent_id: None,
            turn_status: None,
        };
        let history = vec![
            row("u1", MessageRole::User, "first", "1"),
            row("a1", MessageRole::Assistant, "ok", "2"),
            row("u2", MessageRole::User, "second", "3"),
            row("a2", MessageRole::Assistant, "ok", "4"),
            row("u3", MessageRole::User, "latest", "5"),
        ];
        let old_a = new_attachment_id().expect("os randomness");
        let old_b = new_attachment_id().expect("os randomness");
        let latest = new_attachment_id().expect("os randomness");
        let image = |id: &String| AttachmentRef {
            id: id.clone(),
            mime: "image/png".into(),
        };
        let attachments = HashMap::from([
            ("u1".to_string(), vec![image(&old_a)]),
            ("u2".to_string(), vec![image(&old_b)]),
            ("u3".to_string(), vec![image(&latest)]),
        ]);
        let mut messages = compile_turn(&CompileTurnInput {
            attachments: Some(&attachments),
            ..CompileTurnInput::new(&history, CurrentTurnInput::InHistory { message_id: "u3" })
        });
        let reads = std::sync::Mutex::new(Vec::new());
        hydrate_inline_images_with(&mut messages, std::path::Path::new("/att"), |path| {
            reads.lock().unwrap().push(path);
            std::future::ready(Ok(b"img".to_vec()))
        })
        .await;
        assert_eq!(
            *reads.lock().unwrap(),
            vec![std::path::Path::new("/att").join(&latest)],
            "history images are never read"
        );
        let placeholders = messages
            .iter()
            .flat_map(|m| &m.images)
            .filter(|i| !i.inline && i.data_url.is_none())
            .count();
        assert_eq!(placeholders, 2);
    }

    #[tokio::test]
    async fn the_tool_loop_copies_a_hydrated_image_without_copying_its_bytes() {
        let mut message = crate::openai_compat::ChatCompletionMessage::system_user("user", "look");
        message.images = vec![crate::openai_compat::ChatImage {
            id: new_attachment_id().expect("os randomness"),
            mime: "image/png".into(),
            inline: true,
            data_url: None,
        }];
        let mut messages = vec![message];
        hydrate_inline_images_with(&mut messages, std::path::Path::new("/att"), |_| {
            std::future::ready(Ok(vec![7u8; 1024]))
        })
        .await;
        let pass_two = messages.clone();
        let (first, second) = (&messages[0].images[0], &pass_two[0].images[0]);
        assert!(
            matches!((&first.data_url, &second.data_url), (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b)),
            "a clone per tool pass must share the base64, not duplicate it"
        );
    }
}
