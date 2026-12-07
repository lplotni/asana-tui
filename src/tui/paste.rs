//! Images to paste into the editor: from pasted text that names image
//! files (F33c), as a terminal pastes a dragged file, and from the system
//! clipboard (F33d).

use std::path::Path;

use crate::api::attachments::{ReadError, Upload, is_image_name};

/// The image files `text` names, if that's all it is: absolute paths or
/// `file://` URLs ending in an image extension, separated by whitespace,
/// with the escapes and quotes a terminal adds to a dragged file's path.
/// `None` for any other text.
pub fn image_paths(text: &str) -> Option<Vec<String>> {
    let words = shell_words(text)?;
    if words.is_empty() {
        return None;
    }
    words
        .into_iter()
        .map(|word| {
            let path = match word.strip_prefix("file://") {
                Some(url) => percent_decoded(url.strip_prefix("localhost").unwrap_or(url)),
                None => word,
            };
            (path.starts_with('/') && is_image_name(&path)).then_some(path)
        })
        .collect()
}

/// Reads the image files at `paths`, in order. A missing file means the
/// paste was text after all (`Err(None)`); any other problem says why.
pub fn read_images(paths: &[String]) -> Result<Vec<Upload>, Option<String>> {
    paths
        .iter()
        .map(|path| {
            let upload = Upload::read(Path::new(path)).map_err(|err| match err {
                ReadError::Missing(_) => None,
                err => Some(err.to_string()),
            })?;
            if image::guess_format(&upload.bytes).is_err() {
                return Err(Some(format!("{path} isn't an image")));
            }
            Ok(upload)
        })
        .collect()
}

/// The name a clipboard image is attached as.
pub const CLIPBOARD_NAME: &str = "Pasted image.png";

/// The images on the system clipboard: image files copied in a file
/// manager, or else the clipboard's image, as a PNG. Blocks; run it off the
/// event loop.
pub fn clipboard_images() -> Result<Vec<Upload>, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let files = clipboard.get().file_list().unwrap_or_default();
    if !files.is_empty() {
        let paths: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
        if !paths.iter().all(|p| is_image_name(p)) {
            return Err("Only image files can be pasted (asn attach takes any file)".into());
        }
        return read_images(&paths).map_err(|problem| {
            problem.unwrap_or_else(|| "A copied file is no longer there".into())
        });
    }
    match clipboard.get_image() {
        Ok(image) => {
            let bytes = png(image.width, image.height, &image.bytes)?;
            Ok(vec![Upload::new(CLIPBOARD_NAME, bytes)])
        }
        Err(arboard::Error::ContentNotAvailable) => Err("No image on the clipboard".into()),
        Err(err) => Err(err.to_string()),
    }
}

/// RGBA pixels, `width` × `height`, as PNG bytes.
fn png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let malformed = || "The clipboard's image is malformed".to_owned();
    let (width, height) = (
        u32::try_from(width).map_err(|_| malformed())?,
        u32::try_from(height).map_err(|_| malformed())?,
    );
    let image = image::RgbaImage::from_raw(width, height, rgba.to_vec()).ok_or_else(malformed)?;
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// `text` split at whitespace outside quotes, without the quotes and with
/// `\` escapes resolved. `None` if a quote or escape isn't finished.
fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => words.extend(word.take()),
            '\\' => word.get_or_insert_default().push(chars.next()?),
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => word.push(chars.next()?),
                        c => word.push(c),
                    }
                }
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Some(words)
}

/// `text` with `%XX` escapes decoded, as in a `file://` URL.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = (bytes[at] == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(text: &str) -> Option<Vec<String>> {
        image_paths(text)
    }

    #[test]
    fn a_dragged_path_with_escaped_spaces_is_a_path() {
        assert_eq!(
            paths("/Users/ada/Desktop/Screen\\ Shot\\ 2026.png "),
            Some(vec!["/Users/ada/Desktop/Screen Shot 2026.png".to_owned()])
        );
    }

    #[test]
    fn a_quoted_path_is_a_path() {
        assert_eq!(
            paths("'/tmp/a b.png'"),
            Some(vec!["/tmp/a b.png".to_owned()])
        );
        assert_eq!(
            paths("\"/tmp/a b.PNG\""),
            Some(vec!["/tmp/a b.PNG".to_owned()])
        );
    }

    #[test]
    fn a_file_url_is_a_path() {
        assert_eq!(
            paths("file:///Users/ada/My%20Shot.png"),
            Some(vec!["/Users/ada/My Shot.png".to_owned()])
        );
        assert_eq!(
            paths("file://localhost/tmp/a.jpeg"),
            Some(vec!["/tmp/a.jpeg".to_owned()])
        );
    }

    #[test]
    fn several_dropped_files_are_several_paths() {
        assert_eq!(
            paths("/tmp/a.png /tmp/b\\ c.JPG\r\n/tmp/d.webp"),
            Some(vec![
                "/tmp/a.png".to_owned(),
                "/tmp/b c.JPG".to_owned(),
                "/tmp/d.webp".to_owned()
            ])
        );
    }

    #[test]
    fn anything_else_is_text() {
        for text in [
            "",
            "hello",
            "/tmp/notes.txt",
            "tmp/a.png",
            "see /tmp/a.png",
            "'/tmp/a.png",
            "/tmp/a.png /tmp/notes.txt",
            "file:///tmp/notes.txt",
        ] {
            assert_eq!(paths(text), None, "{text:?}");
        }
    }

    /// A file in the temp directory, removed when dropped.
    struct TempFile(String);

    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> TempFile {
            let dir = std::env::temp_dir().join(format!("asn-paste-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            TempFile(path.display().to_string())
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    const PNG_START: &[u8] = b"\x89PNG\r\n\x1a\n rest of the file";

    #[test]
    fn rgba_pixels_become_a_png_of_the_same_size() {
        let red_and_green = [255, 0, 0, 255, 0, 255, 0, 255];

        let bytes = png(2, 1, &red_and_green).unwrap();

        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::Png
        );
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.into_raw(), red_and_green);
    }

    #[test]
    fn too_few_pixels_for_the_size_are_an_error() {
        assert!(png(2, 2, &[0; 4]).is_err());
    }

    #[test]
    fn image_files_are_read_with_their_names() {
        let a = TempFile::new("a.png", PNG_START);
        let b = TempFile::new("b.png", PNG_START);

        let images = read_images(&[a.0.clone(), b.0.clone()]).unwrap();

        let names: Vec<&str> = images.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["a.png", "b.png"]);
        assert_eq!(&*images[0].bytes, PNG_START);
    }

    #[test]
    fn a_missing_file_means_the_paste_was_text() {
        let present = TempFile::new("present.png", PNG_START);

        let result = read_images(&[present.0.clone(), "/no/such/dir/b.png".to_owned()]);

        assert_eq!(result, Err(None));
    }

    #[test]
    fn a_file_that_isnt_an_image_says_so() {
        let fake = TempFile::new("fake.png", b"just text");

        let result = read_images(std::slice::from_ref(&fake.0));

        let Err(Some(reason)) = result else {
            panic!("{result:?}")
        };
        assert!(reason.contains("fake.png"), "{reason}");
        assert!(reason.contains("isn't an image"), "{reason}");
    }
}
