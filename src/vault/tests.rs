use std::path::Path;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::*;

/// Cheap settings so the tests run fast (allowed only under `cfg(test)`).
const TEST_KDF: KdfParams = KdfParams {
    m_kib: 8 * 1024,
    t: 1,
    p: 1,
};
const PASSWORD: &str = "correct horse battery staple";
const SECRET_A: &str = "hunter2-Sup3r-SECRET-a";
const SECRET_B: &str = "ключ-ünïcödé-SECRET-b-🔑";

fn secret(s: &str) -> Zeroizing<String> {
    Zeroizing::new(s.to_owned())
}

fn new_vault(dir: &Path, seal: Seal) -> Vault {
    let mut v = Vault::create(&dir.join("vault.bin"), seal, PASSWORD, TEST_KDF).unwrap();
    v.put("bookmark/1/password", secret(SECRET_A));
    v.put("key/work/passphrase", secret(SECRET_B));
    v.save().unwrap();
    v
}

fn assert_generic<T>(result: Result<T, VaultError>, what: &str) {
    match result {
        Err(VaultError::CouldNotUnlock) => {}
        Err(e) => panic!("{what}: expected the generic error, got {e:?}"),
        Ok(_) => panic!("{what}: opened"),
    }
}

#[test]
fn round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.bin");
    drop(new_vault(dir.path(), Seal::Dpapi));
    assert!(backup_path(&path).is_file(), "the second save keeps a .bak");

    let mut v = Vault::open(&path, Seal::Dpapi, PASSWORD).unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(v.get("bookmark/1/password"), Some(SECRET_A));
    assert_eq!(v.get("key/work/passphrase"), Some(SECRET_B));
    assert_eq!(v.get("missing"), None);
    assert_eq!(v.kdf(), TEST_KDF);

    assert!(v.remove("bookmark/1/password"));
    v.put("empty", secret(""));
    v.save().unwrap();
    let v = Vault::open(&path, Seal::Dpapi, PASSWORD).unwrap();
    assert_eq!(
        v.ids().collect::<Vec<_>>(),
        ["empty", "key/work/passphrase"]
    );
    assert_eq!(v.get("empty"), Some(""));

    assert!(matches!(
        Vault::create(&path, Seal::Dpapi, PASSWORD, TEST_KDF),
        Err(VaultError::AlreadyExists(_))
    ));
    assert!(matches!(
        Vault::open(&dir.path().join("nope.bin"), Seal::Dpapi, PASSWORD),
        Err(VaultError::NotFound(_))
    ));
}

#[test]
fn the_data_key_opens_the_vault_like_the_password_does() {
    let dir = tempfile::tempdir().unwrap();
    let v = new_vault(dir.path(), Seal::Dpapi);
    let dek = Zeroizing::new(*v.dek());
    let path = v.path().to_path_buf();
    drop(v);
    let v = Vault::open_with_dek(&path, Seal::Dpapi, &dek).unwrap();
    assert_eq!(v.get("bookmark/1/password"), Some(SECRET_A));
    assert!(v.check_password(PASSWORD), "the password header is intact");
    let mut wrong = *dek;
    wrong[0] ^= 1;
    assert_generic(
        Vault::open_with_dek(&path, Seal::Dpapi, &wrong),
        "wrong DEK",
    );
    // A password change keeps the data key: Hello's wrapped copy stays good.
    let mut v = v;
    v.change_password("another one", TEST_KDF).unwrap();
    assert_eq!(
        Vault::open_with_dek(&path, Seal::Dpapi, &dek)
            .unwrap()
            .len(),
        2
    );
}

/// Manual helper for screenshots: `CLIMINAL_MAKE_VAULT=<dir> cargo test --release -- --ignored
/// make_a_vault_for_screenshots` writes a portable vault (master password "screenshot") there.
#[test]
#[ignore]
fn make_a_vault_for_screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("CLIMINAL_MAKE_VAULT").expect("dir"));
    let mut v = Vault::create(&dir.join("vault.bin"), Seal::None, "screenshot", TEST_KDF).unwrap();
    v.put("bookmark/demo/password", secret("not-a-real-one"));
    v.save().unwrap();
}

#[test]
fn saves_use_fresh_nonces() {
    let dir = tempfile::tempdir().unwrap();
    let v = new_vault(dir.path(), Seal::None);
    let first = std::fs::read(v.path()).unwrap();
    v.save().unwrap();
    let second = std::fs::read(v.path()).unwrap();
    assert_eq!(first.len(), second.len());
    assert_eq!(
        first[..OFF_GCM_NONCE],
        second[..OFF_GCM_NONCE],
        "same key header"
    );
    assert_ne!(
        first[OFF_GCM_NONCE..],
        second[OFF_GCM_NONCE..],
        "new nonces, new ciphertext"
    );
}

#[test]
fn change_password_keeps_the_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = new_vault(dir.path(), Seal::Dpapi);
    let stronger = KdfParams { t: 2, ..TEST_KDF };
    let start = Instant::now();
    v.change_password("a new and different password", stronger)
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    let path = v.path().to_path_buf();
    drop(v);

    assert_generic(Vault::open(&path, Seal::Dpapi, PASSWORD), "old password");
    let v = Vault::open(&path, Seal::Dpapi, "a new and different password").unwrap();
    assert_eq!(v.kdf(), stronger);
    assert_eq!(v.get("bookmark/1/password"), Some(SECRET_A));
    assert_eq!(v.get("key/work/passphrase"), Some(SECRET_B));

    // The .bak follows the new password: a leaked old one opens nothing.
    let bak = backup_path(&path);
    assert_generic(
        Vault::open(&bak, Seal::Dpapi, PASSWORD),
        "old password on the .bak",
    );
    assert!(Vault::open(&bak, Seal::Dpapi, "a new and different password").is_ok());
}

#[test]
fn backups_open_without_the_windows_seal() {
    let dir = tempfile::tempdir().unwrap();
    let v = new_vault(dir.path(), Seal::Dpapi);
    let backup = dir.path().join("climinal-vault-backup.bin");
    v.export_backup(&backup).unwrap();

    // The backup is the password-protected record only; the sealed vault needs DPAPI.
    assert!(Vault::open(&backup, Seal::None, PASSWORD).is_ok());
    assert_generic(
        Vault::open(&backup, Seal::Dpapi, PASSWORD),
        "backup as sealed",
    );
    assert_generic(
        Vault::open(v.path(), Seal::None, PASSWORD),
        "sealed without DPAPI",
    );
    assert_generic(
        Vault::open(&backup, Seal::None, "wrong"),
        "backup, wrong password",
    );

    let moved = dir.path().join("other-pc").join("vault.bin");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    drop(Vault::import_backup(&backup, PASSWORD, &moved, Seal::Dpapi).unwrap());
    let v = Vault::open(&moved, Seal::Dpapi, PASSWORD).unwrap();
    assert_eq!(v.get("key/work/passphrase"), Some(SECRET_B));
}

#[test]
fn every_failure_is_the_same_error() {
    let dir = tempfile::tempdir().unwrap();
    let plain = new_vault(dir.path(), Seal::None);
    let good = std::fs::read(plain.path()).unwrap();
    let probe = dir.path().join("probe.bin");
    let open = |bytes: &[u8]| {
        std::fs::write(&probe, bytes).unwrap();
        Vault::open(&probe, Seal::None, PASSWORD)
    };
    assert!(open(&good).is_ok());
    assert_generic(
        Vault::open(&probe, Seal::None, "Correct horse battery staple"),
        "wrong password",
    );

    // A flipped bit anywhere: header, key wrap, nonces, ciphertext, tags.
    for at in 0..good.len() {
        for mask in [0x01, 0x80] {
            let mut bad = good.clone();
            bad[at] ^= mask;
            assert_generic(open(&bad), &format!("bit {mask:#x} of byte {at} flipped"));
        }
    }
    // Swapped or downgraded KDF settings.
    for (at, value) in [(8, 16 * 1024u32), (12, 2), (16, 2)] {
        let mut bad = good.clone();
        bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
        assert_generic(open(&bad), &format!("header field at {at} set to {value}"));
    }
    // Cut anywhere, or extended.
    for len in 0..good.len() {
        assert_generic(open(&good[..len]), &format!("truncated to {len} bytes"));
    }
    let mut longer = good.clone();
    longer.push(0);
    assert_generic(open(&longer), "one byte appended");

    // The sealed file: flips in the seal header and the DPAPI blob.
    let sealed_dir = dir.path().join("sealed");
    std::fs::create_dir_all(&sealed_dir).unwrap();
    let sealed = new_vault(&sealed_dir, Seal::Dpapi);
    let good = std::fs::read(sealed.path()).unwrap();
    for at in 0..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 0x01;
        std::fs::write(&probe, &bad).unwrap();
        assert_generic(
            Vault::open(&probe, Seal::Dpapi, PASSWORD),
            &format!("sealed byte {at} flipped"),
        );
    }
    std::fs::write(&probe, &good[..good.len() / 2]).unwrap();
    assert_generic(
        Vault::open(&probe, Seal::Dpapi, PASSWORD),
        "sealed, truncated",
    );
    std::fs::write(&probe, &good).unwrap();
    assert_generic(
        Vault::open(&probe, Seal::Dpapi, "wrong"),
        "sealed, wrong password",
    );
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn files_never_contain_the_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let v = new_vault(dir.path(), Seal::Dpapi);
    let backup = dir.path().join("backup.bin");
    v.export_backup(&backup).unwrap();
    let portable = tempfile::tempdir().unwrap();
    drop(new_vault(portable.path(), Seal::None));

    let files = [
        v.path().to_path_buf(),
        backup_path(v.path()),
        backup,
        portable.path().join("vault.bin"),
    ];
    for file in &files {
        let raw = std::fs::read(file).unwrap();
        for s in [
            SECRET_A,
            SECRET_B,
            "SECRET",
            PASSWORD,
            "bookmark/1/password",
        ] {
            assert!(!contains(&raw, s.as_bytes()), "{s:?} in {}", file.display());
            assert!(
                !contains(&raw, &utf16(s)),
                "{s:?} (UTF-16) in {}",
                file.display()
            );
        }
    }
}

#[test]
fn body_is_padded() {
    let mut map = BTreeMap::new();
    assert_eq!(encode_body(&map, 0).len(), BODY_PAD);
    map.insert("id".to_owned(), secret("x"));
    assert_eq!(encode_body(&map, 0).len(), BODY_PAD);
    map.insert("big".to_owned(), secret(&"y".repeat(300)));
    assert_eq!(encode_body(&map, 0).len(), 2 * BODY_PAD);
    let decoded = decode_body(&encode_body(&map, 0)).unwrap();
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded["big"].len(), 300);
}

#[test]
fn kdf_limits() {
    assert!(KdfParams::START.readable() && KdfParams::FLOOR.readable());
    assert!(KdfParams::FLOOR.meets_floor());
    assert!(
        !KdfParams {
            m_kib: 32 * 1024,
            ..KdfParams::FLOOR
        }
        .meets_floor()
    );
    assert!(
        !KdfParams {
            t: 2,
            ..KdfParams::FLOOR
        }
        .meets_floor()
    );
    for bad in [
        KdfParams {
            m_kib: 8 * 1024 * 1024,
            ..KdfParams::FLOOR
        },
        KdfParams {
            t: 0,
            ..KdfParams::FLOOR
        },
        KdfParams {
            t: 1000,
            ..KdfParams::FLOOR
        },
        KdfParams {
            p: 0,
            ..KdfParams::FLOOR
        },
        KdfParams {
            p: 64,
            ..KdfParams::FLOOR
        },
    ] {
        assert!(!bad.readable(), "{bad:?}");
    }
}

/// Calibrates on this PC and times a real unlock (`docs/PERF.md`):
/// `cargo test --release calibration_report -- --ignored --nocapture`
#[test]
#[ignore]
fn calibration_report() {
    let (kdf, took) = calibrate(Duration::from_secs(1));
    println!("calibrated: {kdf:?}, one derivation {took:?}");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.bin");
    let start = Instant::now();
    let mut v = Vault::create(&path, Seal::Dpapi, PASSWORD, kdf).unwrap();
    println!("create: {:?}", start.elapsed());
    v.put("a", secret(SECRET_A));
    v.save().unwrap();
    drop(v);
    let start = Instant::now();
    let mut v = Vault::open(&path, Seal::Dpapi, PASSWORD).unwrap();
    println!("unlock: {:?}", start.elapsed());
    let start = Instant::now();
    v.change_password("another password entirely", kdf).unwrap();
    println!("change password: {:?}", start.elapsed());
    let start = Instant::now();
    v.change_password_checked("another password entirely", PASSWORD, kdf)
        .unwrap();
    println!(
        "change password, current one checked: {:?}",
        start.elapsed()
    );
}
