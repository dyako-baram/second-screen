use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use time::Duration as CertificateDuration;

const CERTIFICATE_FILE: &str = "host-certificate.der";
const PRIVATE_KEY_FILE: &str = "host-private-key.der";
const PAIRING_KEY_FILE: &str = "pairing-key.bin";

pub struct HostIdentity {
    pub certificate_path: PathBuf,
    pub private_key_path: PathBuf,
    pub pairing_key_path: PathBuf,
    pub fingerprint: String,
    pub pairing_code: String,
}

pub fn load_or_create(directory: &Path) -> io::Result<HostIdentity> {
    fs::create_dir_all(directory)?;
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "TLS identity directory must be a real directory",
        ));
    }
    set_owner_only(directory, true)?;

    let certificate_path = directory.join(CERTIFICATE_FILE);
    let private_key_path = directory.join(PRIVATE_KEY_FILE);
    let pairing_key_path = directory.join(PAIRING_KEY_FILE);
    let certificate_exists = certificate_path.exists();
    let private_key_exists = private_key_path.exists();
    if certificate_exists != private_key_exists {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TLS identity is incomplete; remove the identity directory and create a new pairing",
        ));
    }

    if !certificate_exists {
        let (certificate, private_key) = generate_certificate()?;
        write_new_private(&certificate_path, &certificate)?;
        if let Err(error) = write_new_private(&private_key_path, &private_key) {
            let _ = fs::remove_file(&certificate_path);
            return Err(error);
        }
    }

    if !pairing_key_path.exists() {
        let key = generate_pairing_code()?;
        write_new_private(&pairing_key_path, &key)?;
    }

    validate_private_file(&certificate_path)?;
    validate_private_file(&private_key_path)?;
    validate_private_file(&pairing_key_path)?;
    let certificate = fs::read(&certificate_path)?;
    let pairing_key = fs::read(&pairing_key_path)?;
    if certificate.is_empty()
        || pairing_key.len() != 12
        || !pairing_key.iter().all(u8::is_ascii_digit)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TLS certificate or pairing key has an invalid length",
        ));
    }

    Ok(HostIdentity {
        certificate_path,
        private_key_path,
        pairing_key_path,
        fingerprint: format_fingerprint(&certificate),
        pairing_code: String::from_utf8(pairing_key)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
    })
}

pub fn rotate_pairing_key(path: &Path) -> io::Result<String> {
    let key = generate_pairing_code()?;
    let temporary_path = path.with_extension("bin.new");
    let _ = fs::remove_file(&temporary_path);
    write_new_private(&temporary_path, &key)?;
    fs::rename(&temporary_path, path)?;
    String::from_utf8(key.to_vec())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn generate_pairing_code() -> io::Result<[u8; 12]> {
    const RANGE: u64 = 1_000_000_000_000;
    let limit = u64::MAX - (u64::MAX % RANGE);
    loop {
        let mut random = [0_u8; 8];
        getrandom::fill(&mut random).map_err(|error| {
            io::Error::other(format!("secure random generation failed: {error}"))
        })?;
        let value = u64::from_be_bytes(random);
        if value < limit {
            return Ok(format!("{:012}", value % RANGE)
                .as_bytes()
                .try_into()
                .expect("twelve decimal digits"));
        }
    }
}

fn generate_certificate() -> io::Result<(Vec<u8>, Vec<u8>)> {
    let now = time::OffsetDateTime::now_utc();
    let mut params =
        CertificateParams::new(vec!["secondscreen.local".to_owned()]).map_err(io::Error::other)?;
    params.not_before = now - CertificateDuration::days(1);
    params.not_after = now + CertificateDuration::days(3650);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "Second Screen Host");

    let key_pair = KeyPair::generate().map_err(io::Error::other)?;
    let certificate = params.self_signed(&key_pair).map_err(io::Error::other)?;
    Ok((certificate.der().to_vec(), key_pair.serialize_der()))
}

fn write_new_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

fn validate_private_file(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "TLS identity files must be regular files",
        ));
    }
    set_owner_only(path, false)
}

#[cfg(unix)]
fn set_owner_only(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if directory { 0o700 } else { 0o600 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path, _directory: bool) -> io::Result<()> {
    Ok(())
}

fn format_fingerprint(certificate_der: &[u8]) -> String {
    Sha256::digest(certificate_der)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_DIRECTORY_ID: AtomicU64 = AtomicU64::new(0);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock must be after the Unix epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "second-screen-identity-{}-{nonce}-{}",
                std::process::id(),
                NEXT_DIRECTORY_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create isolated identity test directory");
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn identity_is_stable_and_private_across_restarts() {
        let directory = TestDirectory::new();
        let first = load_or_create(&directory.0).expect("create host identity");
        let second = load_or_create(&directory.0).expect("load host identity");

        assert_eq!(first.fingerprint, second.fingerprint);
        assert_eq!(first.pairing_code, second.pairing_code);
        assert_eq!(first.pairing_code.len(), 12);
        assert!(first.pairing_code.bytes().all(|byte| byte.is_ascii_digit()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&directory.0).unwrap().permissions().mode() & 0o777,
                0o700
            );
            for path in [
                first.certificate_path,
                first.private_key_path,
                first.pairing_key_path,
            ] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
    }

    #[test]
    fn rotating_pairing_code_preserves_certificate_and_replaces_authorization() {
        let directory = TestDirectory::new();
        let first = load_or_create(&directory.0).expect("create host identity");
        let fingerprint = first.fingerprint;
        let previous_code = first.pairing_code;

        let rotated_code =
            rotate_pairing_key(&first.pairing_key_path).expect("rotate pairing code");
        let second = load_or_create(&directory.0).expect("reload rotated identity");

        assert_ne!(rotated_code, previous_code);
        assert_eq!(rotated_code, second.pairing_code);
        assert_eq!(fingerprint, second.fingerprint);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlinked_identity_directory() {
        use std::os::unix::fs::symlink;

        let directory = TestDirectory::new();
        let target = directory.0.join("target");
        let linked = directory.0.join("linked");
        fs::create_dir(&target).expect("create target directory");
        symlink(&target, &linked).expect("create directory symlink");

        let error = match load_or_create(&linked) {
            Ok(_) => panic!("must reject identity directory symlink"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }
}
