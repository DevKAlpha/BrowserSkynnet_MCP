//! The key of the releases and what it signs: see `release.ps1`.
//!
//! - `sign new <secret> <public>`: makes the key. The secret half is kept
//!   behind a password, which it asks for.
//! - `sign latest <secret> <public> <program> <version> <notes> <url> <latest.json>`:
//!   signs the program and writes the file that announces it. Asks for the
//!   password.

use std::fs::{self, File, OpenOptions};
use std::io::Write;

use browser_skynnet::update::signed_as;
use minisign::{sign, KeyAlgorithm, KeyPair, PublicKey, SecretKeyBox};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["new", secret, public] => {
            // Never over another: it would be lost, and with it the updates of
            // everybody who has a version signed with it.
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(secret)?;
            let pair = match KeyPair::generate_encrypted_keypair(KeyAlgorithm::Ed25519, None) {
                Ok(pair) => pair,
                Err(error) => {
                    drop(file);
                    fs::remove_file(secret)?;
                    return Err(error.into());
                }
            };
            let text = pair
                .sk
                .to_box(Some("key of the releases of BrowserSkynnet"))?;
            file.write_all(text.into_string().as_bytes())?;
            fs::write(public, format!("{}\n", pair.pk.to_base64()))?;
        }
        ["latest", secret, public, program, version, notes, url, latest] => {
            let secret = SecretKeyBox::from_string(&fs::read_to_string(secret)?)?;
            let secret = secret.into_secret_key(None)?;
            // Fails when it is not the key the program trusts.
            let public = PublicKey::from_base64(fs::read_to_string(public)?.trim())?;
            let signature = sign(
                Some(&public),
                &secret,
                File::open(program)?,
                Some(&signed_as(version)),
                Some("signature of BrowserSkynnet"),
            )?;
            let announced = json!({
                "version": version,
                "notes": fs::read_to_string(notes)?.trim(),
                "url": url,
                "signature": signature.into_string(),
            });
            fs::write(latest, format!("{announced:#}\n"))?;
        }
        _ => return Err("how to use it is at the top of examples/sign.rs".into()),
    }
    Ok(())
}
