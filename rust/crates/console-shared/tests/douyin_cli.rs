use console_shared::douyin_cli::find_douyin_cli;
use std::ffi::OsStr;
use std::fs;
use tempfile::TempDir;

#[test]
fn resolves_explicit_then_instance_then_path_without_installing_cli() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("UC data");
    let bin = data.join("douyin").join("bin");
    let path_dir = tmp.path().join("external bin");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&path_dir).unwrap();
    let name = if cfg!(windows) {
        "douyin-open-cli.exe"
    } else {
        "douyin-open-cli"
    };
    let local = bin.join(name);
    let path_cli = path_dir.join(name);
    let explicit = tmp.path().join("my custom cli.exe");
    let path = std::env::join_paths([&path_dir]).unwrap();
    fs::write(&local, []).unwrap();
    fs::write(&path_cli, []).unwrap();
    fs::write(&explicit, []).unwrap();

    assert_eq!(
        find_douyin_cli(&data, Some(explicit.as_os_str()), Some(&path)),
        Some(explicit)
    );
    assert_eq!(
        find_douyin_cli(&data, None, Some(&path)),
        Some(local.clone())
    );
    assert_eq!(
        find_douyin_cli(&data, Some(OsStr::new(" ")), None),
        Some(local.clone())
    );
    assert!(find_douyin_cli(&data, Some(OsStr::new("relative.exe")), Some(&path)).is_none());
    assert!(find_douyin_cli(&data, Some(bin.as_os_str()), Some(&path)).is_none());
    let missing = bin.join("missing.exe");
    assert!(find_douyin_cli(&data, Some(missing.as_os_str()), Some(&path)).is_none());

    fs::remove_file(local).unwrap();
    assert_eq!(find_douyin_cli(&data, None, Some(&path)), Some(path_cli));
    assert!(find_douyin_cli(&data, None, None).is_none());
}
