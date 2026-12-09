use crate::{
    AppState, auth,
    media::{MAX_UPLOAD_BYTES, library, valid_filename},
};
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Seek, SeekFrom, Write},
    path::PathBuf,
    time::Duration,
};

const CHUNK_SIZE: usize = 4 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_PENDING: usize = 16;
const EMPTY_PREFIX: [u8; 32] = [0; 32];
type Error = (StatusCode, &'static str);
const STORAGE: Error = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Could not save upload progress.",
);
const CONFLICT: Error = (StatusCode::CONFLICT, "The file name is already in use.");
const CHANGED: Error = (
    StatusCode::CONFLICT,
    "Upload progress changed. Resume to check the latest progress.",
);

struct Files {
    metadata: PathBuf,
    part: PathBuf,
    target: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Upload {
    id: String,
    size: u64,
    offset: u64,
    prefix: [u8; 32],
    published: bool,
}

impl Upload {
    fn response(&self) -> Response {
        Json(json!({
            "id":self.id, "size":self.size, "offset":self.offset, "prefix":hex::encode(self.prefix),
            "complete":self.published, "chunk_size":CHUNK_SIZE,
        }))
        .into_response()
    }
}

fn require_host(headers: &HeaderMap, state: &AppState, name: &str) -> Result<(), Error> {
    if !auth::origin_ok(headers) || auth::role(headers, state) != Some(true) {
        return Err((StatusCode::FORBIDDEN, "Only the host can upload movies."));
    }
    if !valid_filename(name) {
        return Err((StatusCode::BAD_REQUEST, "Invalid movie filename."));
    }
    Ok(())
}

fn directory(state: &AppState) -> PathBuf {
    state.root.join("media/.incoming/resumable")
}

impl Files {
    fn new(state: &AppState, name: &str) -> Self {
        let path = directory(state).join(hex::encode(Sha256::digest(name.as_bytes())));
        Self {
            metadata: path.with_extension("json"),
            part: path.with_extension("part"),
            target: state.root.join("media").join(name),
        }
    }

    fn read(&self) -> Result<Option<Upload>, Error> {
        match fs::read(&self.metadata) {
            Ok(data) => serde_json::from_slice(&data).map(Some).map_err(|_| STORAGE),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(STORAGE),
        }
    }

    fn record(&self, upload: &Upload) -> Result<(), Error> {
        let temp = self.metadata.with_extension("tmp");
        let mut file = fs::File::create(&temp).map_err(|_| STORAGE)?;
        serde_json::to_writer(&mut file, upload).map_err(|_| STORAGE)?;
        file.sync_all().map_err(|_| STORAGE)?;
        fs::rename(&temp, &self.metadata).map_err(|_| STORAGE)
    }

    fn remove(&self) -> Result<(), Error> {
        remove_if_exists(&self.part)?;
        remove_if_exists(&self.metadata)
    }
}

fn remove_if_exists(path: &std::path::Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(STORAGE),
    }
}

fn target_exists(files: &Files) -> Result<bool, Error> {
    match fs::symlink_metadata(&files.target) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(STORAGE),
    }
}

// Called with the resumable and media locks after the movie has been deleted.
pub(crate) fn forget_published(state: &AppState, name: &str) {
    let files = Files::new(state, name);
    if files
        .read()
        .is_ok_and(|record| record.is_some_and(|upload| upload.published))
    {
        let _ = files.remove();
    }
}

fn sweep(state: &AppState) -> Result<usize, Error> {
    let dir = directory(state);
    fs::create_dir_all(&dir).map_err(|_| STORAGE)?;
    let mut pending = 0;
    for entry in fs::read_dir(dir).map_err(|_| STORAGE)? {
        let entry = entry.map_err(|_| STORAGE)?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let expired = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age >= RETENTION);
        if expired {
            remove_if_exists(&path.with_extension("part"))?;
            remove_if_exists(&path.with_extension("tmp"))?;
            remove_if_exists(&path)?;
        } else {
            let upload: Option<Upload> = fs::read(&path)
                .ok()
                .and_then(|data| serde_json::from_slice(&data).ok());
            pending += usize::from(upload.is_none_or(|upload| !upload.published));
        }
    }
    Ok(pending)
}

#[derive(Deserialize)]
pub struct Begin {
    size: u64,
}

pub async fn begin(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Begin>,
) -> Result<Response, Error> {
    require_host(&headers, &state, &name)?;
    if input.size == 0 {
        return Err((StatusCode::BAD_REQUEST, "Choose a nonempty video file."));
    }
    if input.size > MAX_UPLOAD_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "The upload exceeds the server’s file size limit.",
        ));
    }

    let _upload = state.resumable_upload_lock.lock().await;
    let pending = sweep(&state)?;
    let files = Files::new(&state, &name);
    if let Some(upload) = files.read()? {
        if upload.published {
            if target_exists(&files)? {
                if upload.size != input.size {
                    return Err(CONFLICT);
                }
                return Ok(upload.response());
            }
            files.remove()?;
        } else {
            if upload.size != input.size {
                return Err((
                    StatusCode::CONFLICT,
                    "A different-sized upload already has progress under this name. Choose the original file or discard the partial upload.",
                ));
            }
            return finish_if_ready(&state, &files, upload).await;
        }
    }
    if target_exists(&files)? {
        return Err(CONFLICT);
    }
    if pending >= MAX_PENDING {
        return Err((
            StatusCode::CONFLICT,
            "Too many unfinished uploads. Resume or discard one first.",
        ));
    }
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| STORAGE)?;
    let upload = Upload {
        id: hex::encode(nonce),
        size: input.size,
        offset: 0,
        prefix: EMPTY_PREFIX,
        published: false,
    };
    files.record(&upload)?;
    Ok(upload.response())
}

fn request_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

pub async fn append(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Error> {
    require_host(&headers, &state, &name)?;
    let id = request_header(&headers, "upload-id").ok_or(CHANGED)?;
    let offset: u64 = request_header(&headers, "upload-offset")
        .and_then(|offset| offset.parse().ok())
        .ok_or(CHANGED)?;
    let mut expected = EMPTY_PREFIX;
    hex::decode_to_slice(
        request_header(&headers, "upload-prefix").ok_or(CHANGED)?,
        &mut expected,
    )
    .map_err(|_| CHANGED)?;
    let bytes = to_bytes(body, CHUNK_SIZE).await.map_err(|error| {
        use std::error::Error as _;
        if error
            .source()
            .is_some_and(|source| source.is::<http_body_util::LengthLimitError>())
        {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                "The upload chunk is too large.",
            )
        } else {
            (
                StatusCode::BAD_REQUEST,
                "The chunk was interrupted. Resume the upload to retry.",
            )
        }
    })?;
    let guard = state.resumable_upload_lock.clone().lock_owned().await;
    let files = Files::new(&state, &name);
    let upload = files.read()?.ok_or(CHANGED)?;
    if upload.id != id || upload.offset != offset || upload.prefix != expected || upload.published {
        return Err(CHANGED);
    }
    if bytes.is_empty()
        || bytes.len() as u64 != (upload.size - upload.offset).min(CHUNK_SIZE as u64)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "The upload chunk has the wrong length.",
        ));
    }
    // Keep the lock in the worker even if the request is canceled while the disk write is running.
    let (files, upload, _guard) = tokio::task::spawn_blocking(move || {
        let upload = write_chunk(&files, upload, &bytes)?;
        Ok::<_, Error>((files, upload, guard))
    })
    .await
    .map_err(|_| STORAGE)??;
    finish_if_ready(&state, &files, upload).await
}

fn write_chunk(files: &Files, mut upload: Upload, bytes: &Bytes) -> Result<Upload, Error> {
    let mut file = fs::OpenOptions::new()
        .create(upload.offset == 0)
        .write(true)
        .truncate(false)
        .open(&files.part)
        .map_err(|_| STORAGE)?;
    if file.metadata().map_err(|_| STORAGE)?.len() < upload.offset {
        return Err(STORAGE);
    }
    file.set_len(upload.offset).map_err(|_| STORAGE)?;
    file.seek(SeekFrom::Start(upload.offset))
        .map_err(|_| STORAGE)?;
    file.write_all(bytes).map_err(|_| STORAGE)?;
    file.sync_data().map_err(|_| STORAGE)?;
    let mut digest = Sha256::new();
    digest.update(upload.prefix);
    digest.update(bytes);
    upload.prefix = digest.finalize().into();
    upload.offset += bytes.len() as u64;
    files.record(&upload)?;
    Ok(upload)
}

async fn finish_if_ready(
    state: &AppState,
    files: &Files,
    mut upload: Upload,
) -> Result<Response, Error> {
    if upload.offset != upload.size {
        return Ok(upload.response());
    }
    let _media = state.media_lock.lock().await;
    let room = state.room.lock().await;
    // The part and published movie are on the same filesystem. A hard link publishes atomically,
    // refuses to overwrite anything, and lets a retry recognize an already published part.
    match fs::hard_link(&files.part, &files.target) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !same_file::is_same_file(&files.part, &files.target).unwrap_or(false) {
                return Err(CONFLICT);
            }
        }
        Err(_) => return Err(STORAGE),
    }
    upload.published = true;
    files.record(&upload)?;
    let _ = remove_if_exists(&files.part);
    if let Ok(files) = library(&state.root) {
        room.broadcast(&json!({"type":"library", "files":files}));
    }
    Ok(upload.response())
}

pub async fn discard(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Error> {
    require_host(&headers, &state, &name)?;
    let _upload = state.resumable_upload_lock.lock().await;
    let files = Files::new(&state, &name);
    if files.read()?.is_some_and(|upload| !upload.published) {
        files.remove()?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{host_fixture, scratch};
    use axum::http::HeaderValue;

    #[tokio::test]
    async fn chunks_resume_from_the_persisted_checkpoint_and_publish_once() {
        let root = scratch("resumable");
        let (state, mut host) = host_fixture(&root);
        let name = "feature.webm";
        let path = || Path(name.into());
        let size = CHUNK_SIZE as u64 + 3;
        let response = begin(
            State(state.clone()),
            path(),
            host.clone(),
            Json(Begin { size }),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let files = Files::new(&state, name);
        let job = files.read().unwrap().unwrap();
        host.insert("upload-id", HeaderValue::from_str(&job.id).unwrap());
        host.insert("upload-offset", HeaderValue::from_static("0"));
        host.insert(
            "upload-prefix",
            HeaderValue::from_str(&hex::encode(job.prefix)).unwrap(),
        );
        assert_eq!(
            append(
                State(state.clone()),
                path(),
                host.clone(),
                Body::from("short")
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::BAD_REQUEST
        );
        append(
            State(state.clone()),
            path(),
            host.clone(),
            Body::from(vec![9; CHUNK_SIZE]),
        )
        .await
        .unwrap();
        assert!(!files.target.exists());
        assert_eq!(
            append(
                State(state.clone()),
                path(),
                host.clone(),
                Body::from("old")
            )
            .await
            .unwrap_err(),
            CHANGED
        );

        // These bytes were written but never acknowledged by a durable checkpoint.
        fs::OpenOptions::new()
            .append(true)
            .open(&files.part)
            .unwrap()
            .write_all(b"uncommitted")
            .unwrap();
        let restarted = AppState {
            resumable_upload_lock: Default::default(),
            ..state
        };
        let job = files.read().unwrap().unwrap();
        assert_eq!(job.offset, CHUNK_SIZE as u64);
        host.insert(
            "upload-offset",
            HeaderValue::from_str(&job.offset.to_string()).unwrap(),
        );
        host.insert(
            "upload-prefix",
            HeaderValue::from_str(&hex::encode(job.prefix)).unwrap(),
        );
        append(
            State(restarted.clone()),
            path(),
            host.clone(),
            Body::from("end"),
        )
        .await
        .unwrap();
        assert!(files.read().unwrap().unwrap().published);
        let video = fs::read(&files.target).unwrap();
        assert_eq!(video.len() as u64, size);
        assert!(video[..CHUNK_SIZE].iter().all(|&byte| byte == 9));
        assert_eq!(&video[CHUNK_SIZE..], b"end");
        discard(State(restarted), path(), host).await.unwrap();
        assert!(files.target.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
