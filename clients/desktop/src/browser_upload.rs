use super::Viewer;
use base64::{Engine, engine::general_purpose::STANDARD};
use easl_desktop::browser_surface::{AnswerValue, SurfaceFile, Take};
use gpui::{Context, PathPromptOptions, Window};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_FILES: usize = 32;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const FILE_LIMIT: &str = "The files exceed the 8 MiB upload limit.";
const NOT_REGULAR: &str = "Choose regular files, not folders or special files.";
const UNREADABLE: &str = "Could not read the selected files.";

pub(super) fn pick(
    viewer: &Viewer,
    ticket: u64,
    id: String,
    multiple: bool,
    take: Take,
    window: &mut Window,
    cx: &mut Context<Viewer>,
) {
    if !viewer.browser_file_active(ticket, &id) {
        return;
    }
    let picker = cx.prompt_for_paths(PathPromptOptions {
        files: take != Take::Folder,
        directories: take == Take::Folder,
        multiple: multiple && take != Take::Folder,
        prompt: Some("Upload".into()),
    });
    cx.spawn_in(window, async move |viewer, cx| {
        let result = match picker.await {
            Ok(Ok(Some(paths))) if !paths.is_empty() && take != Take::Contents => Ok(Some(AnswerValue::Paths(paths))),
            Ok(Ok(Some(paths))) if !paths.is_empty() => {
                let Ok(Some(read)) = viewer.update_in(cx, |viewer, _, cx| {
                    viewer.browser_file_active(ticket, &id).then(|| {
                        cx.background_executor()
                            .spawn(async move { read_files(&paths, multiple) })
                    })
                }) else {
                    return;
                };
                read.await.map(|files| Some(AnswerValue::Files(files)))
            }
            Ok(Ok(_)) => Ok(None),
            _ => Err("Could not open the file picker."),
        };
        let _ = viewer.update_in(cx, |viewer, window, cx| {
            if viewer.browser_file_active(ticket, &id) {
                viewer.browser_files_chosen(ticket, &id, result, window, cx);
            }
        });
    })
    .detach();
}

fn read_files(paths: &[PathBuf], multiple: bool) -> Result<Vec<SurfaceFile>, &'static str> {
    let max = if multiple { MAX_FILES } else { 1 };
    if !(1..=max).contains(&paths.len()) {
        return Err(if multiple {
            "Choose 1 to 32 files."
        } else {
            "Choose one file."
        });
    }
    let mut remaining = MAX_BYTES;
    paths
        .iter()
        .map(|path| read_file(path, &mut remaining))
        .collect()
}

fn read_file(path: &Path, remaining: &mut usize) -> Result<SurfaceFile, &'static str> {
    let name = path
        .file_name()
        .and_then(|part| part.to_str())
        .filter(|name| !name.is_empty() && name.len() <= 1024)
        .ok_or("Choose files with valid UTF-8 names of at most 1024 bytes.")?;
    if !fs::metadata(path).map_err(|_| UNREADABLE)?.is_file() {
        return Err(NOT_REGULAR);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // A file can be replaced with a FIFO between metadata and open.
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let mut file = options.open(path).map_err(|_| UNREADABLE)?;
    let metadata = file.metadata().map_err(|_| UNREADABLE)?;
    if !metadata.is_file() {
        return Err(NOT_REGULAR);
    }
    let mut bytes = Vec::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        let limit = chunk.len().min(*remaining + 1);
        let read = match file.read(&mut chunk[..limit]) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(UNREADABLE),
        };
        *remaining = remaining.checked_sub(read).ok_or(FILE_LIMIT)?;
        bytes.extend_from_slice(&chunk[..read]);
    }
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|age| u64::try_from(age.as_millis()).ok());
    Ok(SurfaceFile {
        name: name.to_owned(),
        mime: mime(path),
        modified,
        data: STANDARD.encode(bytes),
    })
}

fn mime(path: &Path) -> &'static str {
    const DEFAULT: &str = "application/octet-stream";
    const TYPES: &[(&str, &str)] = &[
        ("avif", "image/avif"),
        ("csv", "text/csv"),
        ("gif", "image/gif"),
        ("heic", "image/heic"),
        ("html", "text/html"),
        ("jpeg", "image/jpeg"),
        ("jpg", "image/jpeg"),
        ("json", "application/json"),
        ("md", "text/markdown"),
        ("mov", "video/quicktime"),
        ("mp3", "audio/mpeg"),
        ("mp4", "video/mp4"),
        ("pdf", "application/pdf"),
        ("png", "image/png"),
        ("svg", "image/svg+xml"),
        ("txt", "text/plain"),
        ("wav", "audio/wav"),
        ("webm", "video/webm"),
        ("webp", "image/webp"),
        ("zip", "application/zip"),
    ];
    let Some(extension) = path.extension().and_then(|part| part.to_str()) else {
        return DEFAULT;
    };
    TYPES.iter().find_map(|&(ext, mime)| extension.eq_ignore_ascii_case(ext).then_some(mime))
        .unwrap_or(DEFAULT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{File, FileTimes},
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "easl-upload-{}-{}",
                std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn upload_count_respects_single_and_multiple_selection() {
        let fixture = Fixture::new();
        let paths: Vec<_> = (0..33)
            .map(|i| {
                let path = fixture.0.join(format!("file-{i}.txt"));
                fs::write(&path, []).unwrap();
                path
            })
            .collect();
        assert!(read_files(&[], true).is_err());
        assert_eq!(read_files(&paths[..1], false).unwrap()[0].name, "file-0.txt");
        assert!(read_files(&paths[..2], false).is_err());
        let files = read_files(&paths[..32], true).unwrap();
        assert_eq!(files.len(), 32);
        assert_eq!(files[31].name, "file-31.txt");
        assert!(read_files(&paths, true).is_err());
    }

    #[test]
    fn upload_limit_counts_decoded_bytes_across_files() {
        let fixture = Fixture::new();
        let paths = ["first", "second", "empty"].map(|name| fixture.0.join(name));
        let first = File::create(&paths[0]).unwrap();
        let second = File::create(&paths[1]).unwrap();
        File::create(&paths[2]).unwrap();
        first.set_len(3 * 1024 * 1024).unwrap();
        second.set_len(5 * 1024 * 1024).unwrap();
        let files = read_files(&paths, true).unwrap();
        assert_eq!(STANDARD.decode(&files[0].data).unwrap().len(), 3 * 1024 * 1024);
        assert_eq!(STANDARD.decode(&files[1].data).unwrap().len(), 5 * 1024 * 1024);
        assert!(files[2].data.is_empty());
        second.set_len(5 * 1024 * 1024 + 1).unwrap();
        assert_eq!(read_files(&paths, true).err(), Some(FILE_LIMIT));
    }

    #[test]
    fn upload_fields_include_basename_mime_milliseconds_and_padded_base64() {
        let fixture = Fixture::new();
        let paths = ["screenshot-é.PNG", "unknown.extension"].map(|name| fixture.0.join(name));
        fs::write(&paths[0], [0xfb, 0xff]).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&paths[0])
            .unwrap()
            .set_times(FileTimes::new().set_modified(
                UNIX_EPOCH + Duration::from_millis(1_600_000_000_000),
            ))
            .unwrap();
        fs::write(&paths[1], []).unwrap();
        let files = read_files(&paths, true).unwrap();
        assert_eq!(files[0].name, "screenshot-é.PNG");
        assert_eq!(files[0].mime, "image/png");
        assert_eq!(files[0].modified, Some(1_600_000_000_000));
        assert_eq!(files[0].data, "+/8=");
        assert_eq!(files[1].mime, "application/octet-stream");
    }

    #[test]
    fn upload_rejects_folders_and_hides_paths_in_read_failures() {
        let fixture = Fixture::new();
        assert_eq!(read_files(&[fixture.0.join("missing.txt")], false).err(), Some(UNREADABLE));
        let folder = fixture.0.join("folder");
        fs::create_dir(&folder).unwrap();
        assert_eq!(read_files(&[folder], false).err(), Some(NOT_REGULAR));
    }

    #[cfg(unix)]
    #[test]
    fn upload_accepts_links_to_files_but_rejects_fifos_and_links_to_special_files() {
        use std::{os::unix::fs::symlink, process::Command};

        let fixture = Fixture::new();
        let regular = fixture.0.join("regular");
        fs::write(&regular, b"ok").unwrap();
        let file_link = fixture.0.join("alias.txt");
        symlink("regular", &file_link).unwrap();
        let files = read_files(&[file_link], false).unwrap();
        assert_eq!(files[0].name, "alias.txt");
        assert_eq!(files[0].data, "b2s=");
        let fifo = fixture.0.join("pipe");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let fifo_link = fixture.0.join("pipe_link");
        symlink("pipe", &fifo_link).unwrap();
        let dir_link = fixture.0.join("dir_link");
        symlink(".", &dir_link).unwrap();
        for path in [fifo, fifo_link, dir_link] {
            assert_eq!(read_files(&[path], false).err(), Some(NOT_REGULAR));
        }
    }
}
