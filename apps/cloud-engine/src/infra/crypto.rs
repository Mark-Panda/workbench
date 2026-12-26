use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use sha2::{Digest, Sha256};

const WIRE_PREFIX: &str = "enc:v1:";

/// 云端敏感凭据信封加密器（AES-256-GCM，随机 96-bit Nonce）。
/// 用于加密存储飞书连接凭据与企业模型供应商 API Key；严禁明文入库或写入日志。
#[derive(Clone)]
pub struct SecretCipher {
    key_bytes: [u8; 32],
}

impl SecretCipher {
    pub fn from_master_material(master: &str) -> Self {
        let digest = Sha256::digest(master.as_bytes());
        let mut key_bytes = [0u8; 32];
        key_bytes.copy_from_slice(&digest);
        Self { key_bytes }
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        let cipher = Aes256Gcm::new_from_slice(&self.key_bytes)
            .map_err(|_| anyhow::anyhow!("invalid aes-256-gcm key"))?;
        let mut nonce_bytes = [0u8; 12];
        rand::fill(&mut nonce_bytes);
        let nonce = Nonce::from(nonce_bytes);
        let ciphertext = cipher
            .encrypt(&nonce, plaintext.as_bytes())
            .map_err(|_| anyhow::anyhow!("secret encryption failed"))?;

        let mut combined = Vec::with_capacity(12 + ciphertext.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ciphertext);
        Ok(format!("{WIRE_PREFIX}{}", STANDARD.encode(combined)))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        let Some(b64) = encoded.strip_prefix(WIRE_PREFIX) else {
            bail!("unsupported secret envelope format");
        };
        let raw = STANDARD
            .decode(b64)
            .map_err(|_| anyhow::anyhow!("invalid base64 in secret envelope"))?;
        if raw.len() <= 12 {
            bail!("truncated secret envelope");
        }
        let (nonce_bytes, ct) = raw.split_at(12);
        let nonce_arr: [u8; 12] = nonce_bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid aes-256-gcm nonce length"))?;
        let nonce = Nonce::from(nonce_arr);
        let cipher = Aes256Gcm::new_from_slice(&self.key_bytes)
            .map_err(|_| anyhow::anyhow!("invalid aes-256-gcm key"))?;
        let plaintext = cipher
            .decrypt(&nonce, ct)
            .map_err(|_| anyhow::anyhow!("secret decryption failed or tampered"))?;
        String::from_utf8(plaintext)
            .map_err(|_| anyhow::anyhow!("decrypted secret is not valid utf-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_rejects_tampered_ciphertext() {
        let cipher = SecretCipher::from_master_material("unit-test-master-secret");
        let secret = "sk-test-secret-never-plaintext";
        let enc1 = cipher.encrypt(secret).unwrap();
        let enc2 = cipher.encrypt(secret).unwrap();
        assert!(enc1.starts_with("enc:v1:"));
        assert_ne!(enc1, enc2, "random nonce must produce distinct ciphertexts");
        assert!(!enc1.contains(secret));
        assert_eq!(cipher.decrypt(&enc1).unwrap(), secret);

        // Tampering must fail authenticated decryption
        let mut tampered = enc1.clone();
        tampered.pop();
        tampered.push(if enc1.ends_with('A') { 'B' } else { 'A' });
        assert!(cipher.decrypt(&tampered).is_err());
    }
}
