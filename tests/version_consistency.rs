//! Every file that states the release version states the same one.
//!
//! PlayOut will compare the version of the service with its own, and an installer that
//! names another version than the binary it carries makes a return to an older
//! release guesswork. `Cargo.toml` is the source; the rest have to follow it.

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn read(path: &str) -> String {
    let full = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("{}: {}", full.display(), e))
}

/// The quoted value that follows `key`, at its first occurrence.
fn quoted_after<'a>(text: &'a str, key: &str) -> &'a str {
    let at = text.find(key).unwrap_or_else(|| panic!("`{}` not found", key)) + key.len();
    text[at..].split('"').nth(1).expect("a quoted value")
}

#[test]
fn the_web_ui_carries_the_service_version() {
    let package: serde_json::Value = serde_json::from_str(&read("web-ui/package.json")).unwrap();
    assert_eq!(package["version"], VERSION, "web-ui/package.json");

    let lock: serde_json::Value = serde_json::from_str(&read("web-ui/package-lock.json")).unwrap();
    assert_eq!(lock["version"], VERSION, "web-ui/package-lock.json");
    assert_eq!(lock["packages"][""]["version"], VERSION, "web-ui/package-lock.json, root package");
}

#[test]
fn the_installers_carry_the_service_version() {
    let nsi = read("installer/PlayoutTranscode.nsi");
    assert_eq!(quoted_after(&nsi, "!define PRODUCT_VERSION"), VERSION, "PlayoutTranscode.nsi");

    // Windows Installer accepts numbers only, so the MSI drops `-alpha.N`.
    let wxs = read("installer/PlayoutTranscode.wxs");
    let numeric = VERSION.split('-').next().unwrap();
    assert_eq!(quoted_after(&wxs, " Version="), numeric, "PlayoutTranscode.wxs");
}
