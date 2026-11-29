use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde::Serialize;
use velvet_artwork::sha256_hex;

const CHALLENGE_CONTEXT: &[u8] = b"velvet-brain-identity-v1\0";

pub(crate) struct BrainIdentity(EcdsaKeyPair);

#[derive(Serialize)]
pub(crate) struct IdentityProof {
    public_key: String,
    signature: String,
    require_auth: bool,
}

impl BrainIdentity {
    pub(crate) fn load_or_create(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("brain-identity.pk8");
        let rng = SystemRandom::new();
        match File::open(&path) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
                    .map_err(|_| anyhow!("could not generate brain identity key"))?;
                // Publish a complete, private key atomically. A concurrent starter may win.
                let mut tmp = tempfile::NamedTempFile::new_in(data_dir)?;
                tmp.write_all(key.as_ref())?;
                tmp.as_file().sync_all()?;
                match tmp.persist_noclobber(&path) {
                    Ok(_) => {
                        #[cfg(unix)]
                        File::open(data_dir)?.sync_all()?;
                    }
                    Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err.error).context("could not persist brain identity"),
                }
            }
            Err(err) => return Err(err).context("could not open brain identity"),
        }

        let file = File::open(&path).context("could not open brain identity")?;
        check_private(&file)?;
        let mut key = Vec::new();
        file.take(1024).read_to_end(&mut key)?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &key, &rng)
            .map_err(|_| anyhow!("invalid stored brain identity key"))?;
        Ok(Self(key))
    }

    pub(crate) fn fingerprint(&self) -> String {
        sha256_hex(self.0.public_key().as_ref())
    }

    pub(crate) fn sign(&self, nonce: &[u8; 32], require_auth: bool) -> Result<IdentityProof> {
        let message = [CHALLENGE_CONTEXT, nonce, &[u8::from(require_auth)]].concat();
        let signature = self
            .0
            .sign(&SystemRandom::new(), &message)
            .map_err(|_| anyhow!("could not sign brain identity challenge"))?;
        Ok(IdentityProof {
            public_key: hex::encode(self.0.public_key().as_ref()),
            signature: hex::encode(signature.as_ref()),
            require_auth,
        })
    }
}

/// This code is provisioned by the operator from the brain host. Phone
/// remotes and a reverse proxy on loopback never receive it via HTTP.
pub(crate) fn load_tv_pair_code(data_dir: &Path) -> Result<String> {
    let path = data_dir.join("tv-pairing-code");
    if !path.try_exists()? {
        let mut tmp = tempfile::NamedTempFile::new_in(data_dir)?;
        writeln!(tmp, "{}", crate::generate_tv_pair_code())?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(&path) {
            Ok(_) => {}
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.error).context("could not persist TV pairing code"),
        }
    }
    let file = File::open(&path).context("could not open TV pairing code")?;
    check_private(&file)?;
    let mut text = String::new();
    file.take(10).read_to_string(&mut text)?;
    let code = text.trim();
    anyhow::ensure!(
        code.len() == 8 && code.bytes().all(|b| b.is_ascii_digit()),
        "invalid TV pairing code"
    );
    Ok(code.to_string())
}

pub(crate) fn replace_tv_pair_code(data_dir: &Path, code: &str) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(data_dir)?;
    writeln!(tmp, "{code}")?;
    tmp.as_file().sync_all()?;
    tmp.persist(data_dir.join("tv-pairing-code"))?;
    #[cfg(unix)]
    File::open(data_dir)?.sync_all()?;
    Ok(())
}

fn check_private(file: &File) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            file.metadata()?.permissions().mode() & 0o777 == 0o600,
            "brain identity and TV pairing files must have mode 0600"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

    #[test]
    fn identity_persists_and_proofs_bind_the_nonce_and_auth_mode() {
        let dir = tempfile::tempdir().unwrap();
        let original = BrainIdentity::load_or_create(dir.path()).unwrap();
        let restarted = BrainIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(original.fingerprint(), restarted.fingerprint());

        let nonce = [42; 32];
        let proof = original.sign(&nonce, true).unwrap();
        let key = UnparsedPublicKey::new(
            &ECDSA_P256_SHA256_ASN1,
            hex::decode(proof.public_key).unwrap(),
        );
        let signature = hex::decode(proof.signature).unwrap();
        let message = |nonce: &[u8; 32], require_auth: u8| {
            [CHALLENGE_CONTEXT, nonce, &[require_auth]].concat()
        };
        assert!(key.verify(&message(&nonce, 1), &signature).is_ok());
        assert!(key.verify(&message(&[0; 32], 1), &signature).is_err());
        assert!(key.verify(&message(&nonce, 0), &signature).is_err());
    }
}
