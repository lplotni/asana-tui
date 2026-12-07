//! `GET /attachments?parent={task}`, and uploads (`POST /attachments`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{ApiError, CONNECT_TIMEOUT, Client, Page, http_client, network};

/// How long a whole file download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Asana's limit for one file (100 MB).
pub const MAX_UPLOAD_BYTES: u64 = 100_000_000;
/// How long one upload may take: 100 MB at about 3 Mbit/s.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// A file to attach: its name and contents.
#[derive(Clone, PartialEq, Eq)]
pub struct Upload {
    pub name: String,
    pub bytes: Arc<[u8]>,
}

impl std::fmt::Debug for Upload {
    /// The name and size; the bytes would flood test output.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Upload({:?}, {} bytes)", self.name, self.bytes.len())
    }
}

/// Why a file couldn't be read for an upload. Each names the file.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("{0}: no such file")]
    Missing(String),
    #[error("{0} is larger than 100 MB, Asana's limit")]
    TooLarge(String),
    #[error("{0}: {1}")]
    Unreadable(String, String),
}

impl Upload {
    pub fn new(name: impl Into<String>, bytes: impl Into<Arc<[u8]>>) -> Upload {
        Upload {
            name: name.into(),
            bytes: bytes.into(),
        }
    }

    /// Reads the file at `path`, named by its file name. A file over
    /// [`MAX_UPLOAD_BYTES`] is refused without reading it.
    pub fn read(path: &Path) -> Result<Upload, ReadError> {
        Upload::read_at_most(path, MAX_UPLOAD_BYTES)
    }

    fn read_at_most(path: &Path, max_bytes: u64) -> Result<Upload, ReadError> {
        let shown = path.display().to_string();
        let unreadable = |err: std::io::Error| match err.kind() {
            std::io::ErrorKind::NotFound => ReadError::Missing(shown.clone()),
            _ => ReadError::Unreadable(shown.clone(), err.to_string()),
        };
        let size = std::fs::metadata(path).map_err(unreadable)?.len();
        if size > max_bytes {
            return Err(ReadError::TooLarge(shown));
        }
        let bytes = std::fs::read(path).map_err(unreadable)?;
        let name = path
            .file_name()
            .map_or_else(|| shown.clone(), |n| n.to_string_lossy().into_owned());
        Ok(Upload::new(name, bytes))
    }

    /// The content type Asana is told, from the name's extension.
    pub fn content_type(&self) -> &'static str {
        let extension = self
            .name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        match extension.as_deref() {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            Some("pdf") => "application/pdf",
            _ => "application/octet-stream",
        }
    }
}

/// Attachment fields shown in the task view.
pub const ATTACHMENT_FIELDS: &str = "name,resource_subtype,size,download_url";

/// A file on a task: uploaded to Asana (`resource_subtype == "asana"`) or a
/// link to another service (`gdrive`, `dropbox`, …).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub gid: String,
    pub name: String,
    pub resource_subtype: String,
    /// Bytes; only known for files uploaded to Asana.
    #[serde(default)]
    pub size: Option<u64>,
    /// A short-lived, pre-signed link to the file itself (no token needed).
    #[serde(default)]
    pub download_url: Option<String>,
}

impl Attachment {
    /// Whether the file is an image we can decode, judged by its name.
    pub fn is_image(&self) -> bool {
        is_image_name(&self.name)
    }
}

/// Whether a file named `name` is an image `asn` shows and pastes: PNG,
/// JPEG, GIF or WebP, by its extension in any case.
pub fn is_image_name(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    matches!(
        extension.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp")
    )
}

impl Client {
    pub async fn attachments_page(
        &self,
        parent_gid: &str,
        offset: Option<&str>,
    ) -> Result<Page<Attachment>, ApiError> {
        let mut query = vec![
            ("parent", parent_gid.to_owned()),
            ("limit", "100".to_owned()),
            ("opt_fields", ATTACHMENT_FIELDS.to_owned()),
        ];
        if let Some(offset) = offset {
            query.push(("offset", offset.to_owned()));
        }
        self.get("/attachments", &query).await
    }

    /// Uploads `file` to the task (or project) `parent_gid` as a
    /// `multipart/form-data` `POST /attachments`; returns the attachment.
    pub async fn upload_attachment(
        &self,
        parent_gid: &str,
        file: &Upload,
    ) -> Result<Attachment, ApiError> {
        #[derive(Deserialize)]
        struct Response {
            data: Attachment,
        }
        let url = format!("{}/attachments", self.base_url);
        let query = [("opt_fields", ATTACHMENT_FIELDS)];
        // A form is sent once, so each attempt (a 429 is retried) builds its own.
        let request = || {
            let part = reqwest::multipart::Part::bytes(file.bytes.to_vec())
                .file_name(file.name.clone())
                .mime_str(file.content_type())
                .expect("the content types are valid");
            let form = reqwest::multipart::Form::new()
                .text("parent", parent_gid.to_owned())
                .part("file", part);
            self.http
                .post(&url)
                .query(&query)
                .multipart(form)
                .timeout(UPLOAD_TIMEOUT)
        };
        let response: Response = self.send(request).await?;
        Ok(response.data)
    }
}

/// Downloads a pre-signed `download_url`. It goes to the file host (S3),
/// not Asana, so the request carries no token. Fails when the file is bigger
/// than `max_bytes`, without reading the rest.
pub async fn download(url: &str, max_bytes: usize) -> Result<Vec<u8>, ApiError> {
    // One client for every download, so connections to the file host are reused.
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let http = HTTP.get_or_init(|| http_client(CONNECT_TIMEOUT, DOWNLOAD_TIMEOUT));
    // `network` drops reqwest's message, which would include the signed URL.
    let mut response = http.get(url).send().await.map_err(network)?;
    let status = response.status();
    if !status.is_success() {
        return Err(ApiError::Status {
            status: status.as_u16(),
            message: "the attachment link didn't work (it may have expired)".into(),
        });
    }
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(ApiError::TooLarge(max_bytes));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if bytes.len() + chunk.len() > max_bytes {
            return Err(ApiError::TooLarge(max_bytes));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> Attachment {
        Attachment {
            gid: "1".into(),
            name: name.into(),
            resource_subtype: "asana".into(),
            size: None,
            download_url: None,
        }
    }

    /// A file in the temp directory, removed when dropped.
    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> TempFile {
            let dir = std::env::temp_dir().join(format!("asn-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            TempFile(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn a_file_is_read_with_its_file_name() {
        let file = TempFile::new("Screen Shot.png", b"png bytes");

        let upload = Upload::read(&file.0).unwrap();

        assert_eq!(upload.name, "Screen Shot.png");
        assert_eq!(&*upload.bytes, b"png bytes");
    }

    #[test]
    fn a_missing_file_is_missing() {
        let result = Upload::read(Path::new("/no/such/dir/asn-shot.png"));

        assert!(matches!(result, Err(ReadError::Missing(_))), "{result:?}");
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let file = TempFile::new("big.png", &[0u8; 10]);

        let result = Upload::read_at_most(&file.0, 9);

        assert!(matches!(result, Err(ReadError::TooLarge(_))), "{result:?}");
    }

    #[test]
    fn a_read_error_names_the_file() {
        let result = Upload::read(Path::new("/no/such/dir/asn-shot.png"));

        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("/no/such/dir/asn-shot.png")
        );
    }

    #[test]
    fn the_content_type_comes_from_the_extension() {
        let of = |name: &str| Upload::new(name, Vec::new()).content_type();

        assert_eq!(of("shot.PNG"), "image/png");
        assert_eq!(of("photo.jpeg"), "image/jpeg");
        assert_eq!(of("photo.jpg"), "image/jpeg");
        assert_eq!(of("anim.gif"), "image/gif");
        assert_eq!(of("pic.webp"), "image/webp");
        assert_eq!(of("Spec.pdf"), "application/pdf");
        assert_eq!(of("notes.txt"), "application/octet-stream");
        assert_eq!(of("png"), "application/octet-stream");
    }

    #[test]
    fn images_are_recognized_by_extension_in_any_case() {
        assert!(named("shot.png").is_image());
        assert!(named("Photo.JPEG").is_image());
        assert!(named("a.b.webp").is_image());
        assert!(!named("Spec.pdf").is_image());
        assert!(!named("png").is_image());
    }
}
