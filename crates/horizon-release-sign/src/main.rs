//! horizon-release-sign: checks a release's signed checksums, and makes new keys
//! (docs/release-flow.md, "Signed checksums"). The signing itself is tools/ci/sign_release.sh: the
//! job that holds the private key runs only the runner's sha256sum and OpenSSL, no code from the
//! repository.
//!
//!     horizon-release-sign verify --tag v2026.10.19 [--key <base64>] [--mldsa-key <base64>] [--publishing] <folder>
//!     horizon-release-sign keygen --public-out key.pub | gh secret set RELEASE_SIGNING_KEY --env release
//!     horizon-release-sign keygen --mldsa65 --public-out key.pub | gh secret set RELEASE_SIGNING_KEY_MLDSA65 --env release
//!
//! `verify` checks SHA256SUMS.sig (and SHA256SUMS.mldsa65.sig once an ML-DSA-65 key is pinned) and
//! every file SHA256SUMS lists with the keys built in from release-keys.txt and
//! release-keys-mldsa65.txt, or with `--key` and `--mldsa-key` (either replaces both built-in
//! lists), as `horizon-server update` does. With `--publishing` (release.yml) a release may go out
//! unsigned, or signed with a key nobody can check yet, only while release-keys.txt lists no key;
//! once it lists one, anything servers would refuse fails the release.

use horizon_release_sign::{
    Keys, PQ_SIGNATURE, PqSigningKey, SIGNATURE, SUMS, Sha256, Signatures, SigningKey, parse_keys,
    parse_pq_keys, trusted_keys, verify,
};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("verify") => check_folder(&args[1..]),
        Some("keygen") => keygen(&args[1..]),
        _ => Err(
            "usage: horizon-release-sign verify --tag <tag> [--key <base64>]... \
             [--mldsa-key <base64>]... [--publishing] <folder> | keygen [--mldsa65] --public-out <file>"
                .into(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("horizon-release-sign: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The values of every `--name value` in `args`, and the other arguments.
fn options(args: &[String], name: &str) -> (Vec<String>, Vec<String>) {
    let mut values = Vec::new();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == name {
            values.extend(it.next().cloned());
        } else {
            rest.push(arg.clone());
        }
    }
    (values, rest)
}

fn tag_of(args: &[String]) -> Result<(String, Vec<String>), String> {
    let (tags, rest) = options(args, "--tag");
    let tag = tags.into_iter().next().ok_or("--tag <tag> is needed")?;
    Ok((tag, rest))
}

fn file_hash(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha256::default();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            return Ok(hash.hex());
        }
        hash.update(&buffer[..n]);
    }
}

/// Checks a folder holding a release's assets, as the launcher does.
fn check_folder(args: &[String]) -> Result<(), String> {
    let (tag, rest) = tag_of(args)?;
    let (ed25519, rest) = options(&rest, "--key");
    let (ml_dsa_65, rest) = options(&rest, "--mldsa-key");
    let publishing = rest.iter().any(|a| a == "--publishing");
    let folder = PathBuf::from(
        rest.iter()
            .find(|a| *a != "--publishing")
            .ok_or("verify needs the release's folder")?,
    );
    let keys = if ed25519.is_empty() && ml_dsa_65.is_empty() {
        trusted_keys()
    } else {
        Keys {
            ed25519: parse_keys(&ed25519.join("\n"))?,
            ml_dsa_65: parse_pq_keys(&ml_dsa_65.join("\n"))?,
        }
    };
    let sums = std::fs::read(folder.join(SUMS)).map_err(|e| format!("{SUMS}: {e}"))?;
    let pq_signature = std::fs::read_to_string(folder.join(PQ_SIGNATURE)).ok();
    if pq_signature.is_some() && keys.ml_dsa_65.is_empty() {
        println!(
            "{tag}: {PQ_SIGNATURE} not checked: no ML-DSA-65 key is pinned (release-keys-mldsa65.txt)"
        );
    }
    // Publishing unchecked is only for before any key is listed: a pinned ML-DSA key alone still
    // goes through verify, which refuses it (hybrid, never post-quantum alone).
    let no_keys = keys.ed25519.is_empty() && keys.ml_dsa_65.is_empty();
    let listed = match std::fs::read_to_string(folder.join(SIGNATURE)) {
        Ok(signature) if !no_keys => {
            let signatures = Signatures {
                ed25519: Some(&signature),
                ml_dsa_65: pq_signature.as_deref(),
            };
            verify(&tag, &sums, signatures, &keys)?
        }
        Ok(_) if publishing && no_keys => {
            println!(
                "::warning::{tag}: signed, but release-keys.txt lists no key yet, so launchers can't check it"
            );
            horizon_release_sign::parse_sums(&String::from_utf8_lossy(&sums))?
        }
        Err(_) if publishing && no_keys => {
            println!(
                "::warning::{tag}: published with {SUMS} but unsigned: release-keys.txt lists no key yet"
            );
            horizon_release_sign::parse_sums(&String::from_utf8_lossy(&sums))?
        }
        Ok(_) => return Err("no key to check the signature with".into()),
        Err(_) => {
            return Err(format!(
                "{tag} has no {SIGNATURE}: launchers would refuse it (is the release environment's \
                 RELEASE_SIGNING_KEY set?)"
            ));
        }
    };
    for (name, hex) in &listed {
        horizon_release_sign::check(name, hex, &file_hash(&folder.join(name))?)?;
    }
    let checked = if keys.ml_dsa_65.is_empty() || keys.ed25519.is_empty() {
        ""
    } else {
        ", signed with Ed25519 and ML-DSA-65"
    };
    println!("{tag}: {} files match {SUMS}{checked}", listed.len());
    Ok(())
}

/// Prints a new private key to stdout, which must be a pipe (into `gh secret set`), never a
/// terminal, and writes its public key to `--public-out`. Ed25519, or ML-DSA-65 with `--mldsa65`.
fn keygen(args: &[String]) -> Result<(), String> {
    let (public_out, rest) = options(args, "--public-out");
    let public_out = public_out
        .into_iter()
        .next()
        .ok_or("keygen needs --public-out <file>")?;
    if std::io::stdout().is_terminal() {
        return Err(
            "keygen writes the private key to its output: pipe it into `gh secret set`".into(),
        );
    }
    let (public, secret) = if rest.iter().any(|a| a == "--mldsa65") {
        let (key, secret) = PqSigningKey::generate()?;
        (key.public_base64(), secret)
    } else {
        let (key, secret) = SigningKey::generate()?;
        (key.public_base64(), secret)
    };
    std::fs::write(&public_out, public + "\n").map_err(|e| e.to_string())?;
    let mut out = std::io::stdout().lock();
    out.write_all(secret.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| e.to_string())
}
