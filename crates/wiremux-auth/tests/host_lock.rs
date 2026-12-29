//! Keep wiremux-auth versions compatible with a host lock.

#[test]
fn cargo_toml_aligns_keyring_reqwest_toml() {
    let manifest = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    assert!(
        manifest.contains("toml = \"1.1\""),
        "toml must accept a 1.1.5 host lock, got:\n{manifest}"
    );
    assert!(
        !manifest.contains("toml = \"1.1.6\""),
        "1.1.6 floor rejects a 1.1.5 host lock"
    );
    assert!(
        manifest.contains("version = \"0.13"),
        "reqwest must be 0.13 so a 0.13 host does not pull 0.12, got:\n{manifest}"
    );
    assert!(
        manifest.contains("keyring = { version = \"4.2\""),
        "keyring must be 4.x so a 4.x host does not pull 3.x, got:\n{manifest}"
    );
    assert!(
        manifest.contains("default = [\"net\", \"pkce\", \"device\"]"),
        "net must be a default feature, got:\n{manifest}"
    );
    assert!(
        manifest.contains("\"aws_lc_rs\""),
        "jsonwebtoken must keep aws_lc_rs on net, got:\n{manifest}"
    );
    assert!(
        manifest.contains("jsonwebtoken = { version = \"12\""),
        "jsonwebtoken must be 12, got:\n{manifest}"
    );
    assert!(
        !manifest.contains("rust_crypto"),
        "jsonwebtoken must not enable rust_crypto, got:\n{manifest}"
    );
    assert!(
        manifest
            .lines()
            .filter(|line| line.contains("jsonwebtoken"))
            .all(|line| !line.contains("version = \"10\"") && !line.contains("version = \"11\"")),
        "jsonwebtoken line must not pin version 10 or 11, got:\n{manifest}"
    );
}

/// `reqwest` 0.13.6 pulls `tower-http` 0.7. This crate does not call
/// `tower-http`. Redirects stay `Policy::none`. Compression and gRPC
/// classify breaking changes in 0.7 do not have call sites here.
#[test]
fn cargo_lock_pins_reviewed_reqwest() {
    let lock = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"));
    let reqwest = lock_package_version(lock, "reqwest");
    assert!(
        semver3(reqwest) >= (0, 13, 6),
        "Cargo.lock reqwest must be 0.13.6 or newer, got {reqwest}"
    );
    let tower_http = lock_package_version(lock, "tower-http");
    let (major, minor, _) = semver3(tower_http);
    assert_eq!(
        (major, minor),
        (0, 7),
        "Cargo.lock tower-http must be the reviewed 0.7 line, got {tower_http}"
    );
}

/// zbus 5.19.2 patches RUSTSEC-2026-0740 and RUSTSEC-2026-0741.
/// keyring stays 4.2. See #871.
#[test]
fn cargo_lock_pins_zbus_5192() {
    let lock = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"));
    let zbus = lock_package_version(lock, "zbus");
    assert!(
        semver3(zbus) >= (5, 19, 2),
        "Cargo.lock zbus must be 5.19.2 or newer on the 5.x line, got {zbus}"
    );
    let zvariant = lock_package_version(lock, "zvariant");
    assert!(
        semver3(zvariant) >= (5, 15, 2),
        "Cargo.lock zvariant must be 5.15.2 or newer, got {zvariant}"
    );
    let keyring = lock_package_version(lock, "keyring");
    assert_eq!(
        keyring, "4.2.0",
        "Cargo.lock keyring must stay 4.2.0, got {keyring}"
    );
}

fn lock_package_version<'a>(lock: &'a str, name: &str) -> &'a str {
    let header = format!("name = \"{name}\"");
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line != header {
            continue;
        }
        let version = lines
            .next()
            .unwrap_or_else(|| panic!("{name} version line"));
        return version
            .strip_prefix("version = \"")
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or_else(|| panic!("{name} quoted version, got {version}"));
    }
    panic!("Cargo.lock missing package {name}");
}

fn semver3(version: &str) -> (u32, u32, u32) {
    let mut parts = version.split('.');
    let major = parts
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("major in {version}"));
    let minor = parts
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("minor in {version}"));
    let patch = parts
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("patch in {version}"));
    (major, minor, patch)
}
