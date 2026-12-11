# Ledgerful updater trust proof

This standalone feasibility probe verifies the four published `v0.2.21` engine archives. It takes local files, reads them without extracting or executing them, and has no network, installer, process-termination, or replacement code. A refusal exits nonzero. This source snapshot does not change the product updater or its release policy.

The probe uses Sigstore Verify `0.18.0` with default features disabled and only `aws-lc-rs` enabled. It requires a v0.3 blob bundle with a transparency inclusion proof, the exact URI SAN for Ledgerful's release workflow at `refs/tags/v0.2.21`, and the exact GitHub Actions OIDC issuer. It leaves the verifier's certificate, transparency, and timestamp checks enabled. The archive SHA-256 is computed by streaming at most 80 MiB plus one byte, and the bundle is limited to 64 KiB plus one byte. The named fixture's digest is checked separately after signature verification. The `.sha256` sidecar is never read.

## Independent root pin

Supply the SHA-256 of the trusted-root JSON through the hosted proof's reviewed configuration. Authenticate the corresponding public-good TUF target through a previously trusted bootstrap and record its provenance before accepting the pin. The executable accepts only its built-in root, and rejects a supplied digest that does not match those exact bytes. It neither downloads a root nor accepts one from the release bundle.

For comparison, the root JSON embedded by the tagged crate source and published `sigstore-trust-root` `0.18.0` package was byte-identical in this review. Its observed SHA-256 was `6494e21ea73fa7ee769f85f57d5a3e6a08725eae1e38c755fc3517c9e6bc0b66`. Comparing two copies from the same upstream project does not establish an independent trust pin. [Tagged root source](https://github.com/sigstore/sigstore-rust/blob/a8e4012003b7a8eb0de0f82ee6cf085723b1875f/crates/sigstore-trust-root/src/trusted_root.json)

## Proposed hosted proof

Use an isolated, read-only workflow with no signing or publishing credentials. Stage the public archives and bundles from the release, and record the fetched SHA-256 of each file. Resolve and review a hosted Cargo lockfile for this source-only snapshot, retain it in the receipt, and build with `--locked` on Rust `1.98.1`. Do not use the proof's embedded-root digest as the source of the independent pin. [Release assets](https://github.com/Ryan-AI-Studios/Ledgerful/releases/tag/v0.2.21) · [Signing run](https://github.com/Ryan-AI-Studios/Ledgerful/actions/runs/48776439772)

Run the resulting binary on Windows x64, Linux x64, and both supported macOS architectures. Disable network access for verification after input staging. Record the exact build commit, Rust version, lockfile digest, runner target, command exit statuses, and SHA-256 of every verifier input before and after each run. Use Cosign `v3.1.3`, the producer workflow version, as an independent reference verifier against the authenticated root file and the same signer policy.

```sh
ledgerful-updater-trust-proof v0.2.21 "$ARCHIVE" "$BUNDLE" "$APPROVED_ROOT_SHA256"

cosign verify-blob --trusted-root "$APPROVED_ROOT_JSON" \
  --bundle "$BUNDLE" \
  --certificate-identity 'https://github.com/Ryan-AI-Studios/Ledgerful/.github/workflows/release.yml@refs/tags/v0.2.21' \
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' "$ARCHIVE"
```

| Case | Expected proof result |
| --- | --- |
| Genuine archive and bundle for each of the four allowed names | Exit zero and report the exact archive and trusted-root digests. The reference verifier also accepts. |
| Flip an archive byte and write a matching replacement sidecar | Reject at signature verification even though the replacement sidecar matches the changed bytes. |
| Valid older archive and corresponding bundle staged under an allowed name with the requested tag still `v0.2.21` | Reject at signature verification because its signer URI identifies a different tag. Passing the older tag directly also fails the fixture tag check. |
| Genuine archive and bundle with a different expected issuer in the reference command | Reference verifier rejects. The probe keeps its issuer fixed and has no issuer override. |
| Missing, malformed, oversized, or non-v0.3 bundle | Reject before archive extraction. The fixture has no extraction path. |
| Remove or modify the Rekor inclusion proof or signed checkpoint | Reject even with genuine archive bytes. |
| Rename a different genuine same-tag archive to another allowed name and use its genuine bundle | Signature can authenticate the source archive bytes, but the fixture's expected-name digest check rejects the renamed artifact. |
| Wrong root pin or archive above 80 MiB | Reject without verification success. |

This proof leaves production tag discovery, downgrade policy, target archive parsing, and atomic publication to the updater. It does not verify GitHub SLSA attestations. Cryptographic interoperability, the resolved dependency graph, and release-target builds still need hosted validation. [Sigstore verifier API](https://docs.rs/sigstore-verify/0.18.0/sigstore_verify/struct.Verifier.html)
