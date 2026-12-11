use crate::commands::release::pins::GITHUB_OWNER_REPO;
use miette::{IntoDiagnostic, Result, WrapErr, miette};
use sigstore_verify::trust_root::{SIGSTORE_PRODUCTION_TRUSTED_ROOT, TrustedRoot};
use sigstore_verify::types::{
    Bundle, Sha256Hash,
    bundle::{MediaType, SignatureContent},
};
use sigstore_verify::{IdentityMatcher, VerificationPolicy, Verifier};

const OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
// Public-good trusted_root.json authenticated through the producer's Sigstore
// TUF bootstrap (root v14 through v16, timestamp 858, snapshot 166, targets 14).
const TRUSTED_ROOT_SHA256: &str =
    "6494e21ea73fa7ee769f85f57d5a3e6a08725eae1e38c755fc3517c9e6bc0b66";

pub(super) fn verify_release_bundle(tag: &str, digest: &str, bytes: &[u8]) -> Result<()> {
    if super::sha256_hex(SIGSTORE_PRODUCTION_TRUSTED_ROOT.as_bytes()) != TRUSTED_ROOT_SHA256 {
        return Err(miette!(
            "Embedded Sigstore trust root differs from the authenticated root"
        ));
    }

    let bundle = Bundle::from_json(std::str::from_utf8(bytes).into_diagnostic()?)
        .into_diagnostic()
        .wrap_err("Invalid Sigstore bundle")?;
    if bundle.media_type() != MediaType::Bundle0_3
        || !matches!(&bundle.content, SignatureContent::MessageSignature(_))
        || !bundle.has_inclusion_proof()
    {
        return Err(miette!(
            "Expected a Sigstore v0.3 blob bundle with a log inclusion proof"
        ));
    }

    let root = TrustedRoot::from_json(SIGSTORE_PRODUCTION_TRUSTED_ROOT).into_diagnostic()?;
    let verifier = Verifier::new(&root).into_diagnostic()?;
    let signer = format!(
        "https://github.com/{GITHUB_OWNER_REPO}/.github/workflows/release.yml@refs/tags/{tag}"
    );
    let policy = VerificationPolicy::new(IdentityMatcher::Uri(signer), OIDC_ISSUER);
    let digest = Sha256Hash::from_hex(digest).into_diagnostic()?;
    verifier
        .verify(digest, &bundle, &policy)
        .into_diagnostic()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Read;

    #[test]
    #[ignore = "requires separately staged v0.2.21 archive and bundle fixtures"]
    fn verifies_published_fixture_and_rejects_changed_bytes_and_tag() {
        fn fixture(variable: &str, maximum: u64) -> Vec<u8> {
            let path = std::env::var_os(variable).expect("set the hosted fixture path");
            let mut bytes = Vec::new();
            File::open(path)
                .unwrap()
                .take(maximum + 1)
                .read_to_end(&mut bytes)
                .unwrap();
            assert!(!bytes.is_empty() && bytes.len() as u64 <= maximum);
            bytes
        }

        let mut archive = fixture(
            "LEDGERFUL_TEST_RELEASE_ARCHIVE",
            super::super::MAX_ARCHIVE_BYTES,
        );
        let bundle = fixture(
            "LEDGERFUL_TEST_RELEASE_BUNDLE",
            super::super::MAX_BUNDLE_BYTES,
        );
        let digest = super::super::sha256_hex(&archive);
        verify_release_bundle("v0.2.21", &digest, &bundle).expect("verify the published bundle");
        assert!(verify_release_bundle("v0.2.20", &digest, &bundle).is_err());

        archive[0] ^= 1;
        let modified_digest = super::super::sha256_hex(&archive);
        assert!(verify_release_bundle("v0.2.21", &modified_digest, &bundle).is_err());
    }
}
