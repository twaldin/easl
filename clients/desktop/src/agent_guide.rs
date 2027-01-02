use std::{fs, io, path::Path};

const FOLDER: &str = "agent-guide";
const FILES: [(&str, &[u8]); 2] = [
    (
        "AGENTS.md",
        concat!(
            "# Configure Easl Desktop\n\nEasl Desktop version: `",
            env!("CARGO_PKG_VERSION"),
            "`\n\n",
            include_str!("../assets/agent-guide.md"),
        )
        .as_bytes(),
    ),
    ("generated.ts", include_bytes!("../../ts/src/generated.ts")),
];

pub(super) fn install(config: &Path) -> io::Result<()> {
    let dir = config.join(FOLDER);
    fs::create_dir_all(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(format!("{} is not a directory", dir.display())));
    }
    for (name, bytes) in FILES {
        let path = dir.join(name);
        match path.symlink_metadata() {
            Ok(info) if !info.is_file() => {
                return Err(io::Error::other(format!("{} is not a regular file", path.display())));
            }
            Ok(info) if info.len() == bytes.len() as u64 && fs::read(&path)? == bytes => continue,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        crate::viewer::atomic_private_write(&path, &dir, bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn installs_current_files_in_the_guide_directory_and_leaves_other_files_alone() {
        let config = tempfile::tempdir().unwrap();
        let config = config.path();
        let root_guide = config.join("AGENTS.md");
        let root_code = config.join("generated.ts");
        fs::write(&root_guide, "user instructions").unwrap();
        fs::write(&root_code, "user code").unwrap();
        install(config).unwrap();

        let dir = config.join("agent-guide");
        let guide = dir.join("AGENTS.md");
        let types = dir.join("generated.ts");
        let other = dir.join("notes.md");
        fs::write(&other, "notes").unwrap();
        fs::write(&guide, "previous version").unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::options().write(true).open(&types).unwrap().set_modified(old).unwrap();
        install(config).unwrap();

        let text = fs::read_to_string(&guide).unwrap();
        assert!(text.contains(concat!("Easl Desktop version: `", env!("CARGO_PKG_VERSION"), "`")));
        assert_eq!(fs::read(&types).unwrap(), include_bytes!("../../ts/src/generated.ts"));
        assert_eq!(types.metadata().unwrap().modified().unwrap(), old);
        assert_eq!(fs::read_to_string(&root_guide).unwrap(), "user instructions");
        assert_eq!(fs::read_to_string(&root_code).unwrap(), "user code");
        assert_eq!(fs::read_to_string(&other).unwrap(), "notes");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_links_that_could_redirect_the_guide_to_user_files() {
        use std::os::unix::fs::symlink;

        let config = tempfile::tempdir().unwrap();
        let config = config.path();
        let root_guide = config.join("AGENTS.md");
        fs::write(&root_guide, "user instructions").unwrap();
        let dir = config.join("agent-guide");
        symlink(config, &dir).unwrap();
        assert!(install(config).is_err());
        assert!(!config.join("generated.ts").exists());

        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        let linked_guide = dir.join("AGENTS.md");
        symlink(&root_guide, &linked_guide).unwrap();
        assert!(install(config).is_err());
        assert_eq!(fs::read_link(&linked_guide).unwrap(), root_guide);
        assert_eq!(fs::read_to_string(&root_guide).unwrap(), "user instructions");
    }
}
