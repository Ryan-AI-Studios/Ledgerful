use sha2::{Digest, Sha256};
use sigstore_verify::trust_root::{SIGSTORE_PRODUCTION_TRUSTED_ROOT, TrustedRoot};
use sigstore_verify::types::{
    Bundle, Sha256Hash,
    bundle::{MediaType, SignatureContent},
};
use sigstore_verify::{IdentityMatcher, VerificationPolicy, Verifier};
use std::error::Error;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

const RELEASE_TAG: &str = "v0.2.21";
const SIGNER: &str =
    "https://github.com/Ryan-AI-Studios/Ledgerful/.github/workflows/release.yml@refs/tags/v0.2.21";
const ISSUER: &str = "https://token.actions.githubusercontent.com";
const MAX_BUNDLE_BYTES: u64 = 64 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 80 * 1024 * 1024;

// Fixture coordinates from the published release. The signature authenticates
// the bytes and signer. These digests separately scope this proof to exact assets.
const FIXTURES: [(&str, &str); 4] = [
    (
        "ledgerful-x86_64-pc-windows-msvc.zip",
        "fbf9494bf3e2b0a8fe2a407585053d160135f218401827d82cb2e89e4194987e",
    ),
    (
        "ledgerful-x86_64-unknown-linux-gnu.tar.gz",
        "94f90997651480dea484ca3f0b8d0e78dc0b068b8035778628243a5f2c8c5a4e",
    ),
    (
        "ledgerful-x86_64-apple-darwin.tar.gz",
        "182b418286d02f255dcabff57421b0d3deba8bfd6ab73915fbb5129b3e588452",
    ),
    (
        "ledgerful-aarch64-apple-darwin.tar.gz",
        "d5d58161d52cb226e19e27877e622e9d56807e9381e44ae8ec51a829097292f5",
    ),
];

fn main() -> ExitCode {
    match verify_fixture() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("refused: {error}");
            ExitCode::FAILURE
        }
    }
}

fn verify_fixture() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [tag, archive, bundle, root_pin] = arguments.as_slice() else {
        return Err(
            "usage: ledgerful-updater-trust-proof v0.2.21 <archive> <bundle> <trusted-root-sha256>"
                .into(),
        );
    };
    if tag.to_str() != Some(RELEASE_TAG) {
        return Err("only the exact v0.2.21 fixture is supported".into());
    }

    let archive = Path::new(archive);
    let archive_name = archive.file_name().and_then(|name| name.to_str());
    let (name, expected_digest) = FIXTURES
        .into_iter()
        .find(|(name, _)| Some(*name) == archive_name)
        .ok_or("unexpected v0.2.21 archive name")?;

    let root_bytes = SIGSTORE_PRODUCTION_TRUSTED_ROOT.as_bytes();
    let root_digest = format!("{:x}", Sha256::digest(root_bytes));
    let root_pin = root_pin.to_str().ok_or("root pin must be UTF-8")?;
    if root_pin.len() != 64
        || !root_pin
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("root pin must be 64 lowercase hexadecimal characters".into());
    }
    if root_digest != root_pin {
        return Err(format!(
            "embedded trusted root does not match independent pin (observed {root_digest})"
        )
        .into());
    }
    let root = TrustedRoot::from_json(SIGSTORE_PRODUCTION_TRUSTED_ROOT)?;
    let verifier = Verifier::new(&root)?;

    let mut bundle_bytes = Vec::new();
    open_regular(Path::new(bundle))?
        .take(MAX_BUNDLE_BYTES + 1)
        .read_to_end(&mut bundle_bytes)?;
    if bundle_bytes.len() as u64 > MAX_BUNDLE_BYTES {
        return Err("bundle exceeds 64 KiB".into());
    }
    let bundle = Bundle::from_json(std::str::from_utf8(&bundle_bytes)?)?;
    if bundle.media_type() != MediaType::Bundle0_3
        || !matches!(&bundle.content, SignatureContent::MessageSignature(_))
        || !bundle.has_inclusion_proof()
    {
        return Err("expected a v0.3 blob signature bundle with a log inclusion proof".into());
    }

    let archive_digest = archive_sha256(open_regular(archive)?)?;
    let digest = Sha256Hash::from_hex(&archive_digest)?;
    let policy = VerificationPolicy::new(IdentityMatcher::Uri(SIGNER.to_owned()), ISSUER);
    verifier
        .verify(digest, &bundle, &policy)
        .map_err(|error| format!("Sigstore verification failed: {error}"))?;
    if archive_digest != expected_digest {
        return Err(
            format!("verified archive digest does not match the fixture named {name}").into(),
        );
    }

    println!(
        "verified tag={RELEASE_TAG} archive={name} archive_sha256={archive_digest} trusted_root_sha256={root_digest}"
    );
    Ok(())
}

fn open_regular(path: &Path) -> Result<File, Box<dyn Error>> {
    if !path.metadata()?.is_file() {
        return Err(format!("not a regular input file: {}", path.display()).into());
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(format!("not a regular opened input: {}", path.display()).into());
    }
    Ok(file)
}

fn archive_sha256(file: File) -> Result<String, Box<dyn Error>> {
    let mut limited = file.take(MAX_ARCHIVE_BYTES + 1);
    let mut hash = Sha256::new();
    let mut chunk = [0; 64 * 1024];
    let mut bytes = 0;
    loop {
        let count = limited.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if bytes > MAX_ARCHIVE_BYTES {
            return Err("archive exceeds 80 MiB".into());
        }
        hash.update(&chunk[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
