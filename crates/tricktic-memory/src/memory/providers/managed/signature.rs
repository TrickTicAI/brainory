//! Narrow OpenPGP v4 detached RSA verifier for Anthropic's release manifest.
//! Public key bytes are pinned independently of the network. No keyring,
//! credentials, gpg subprocess or mutable host trust database is involved.
use super::{Error, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA512};

const KEY: &[u8] = include_bytes!("release-key.asc");
const KEY_SHA256: &str = "bd70a5e4a268002704024ceba7f8446024114e94f3f0bdd11c23a9e592be81c6";
// Official primary fingerprint: 31DDDE24DDFAB679F42D7BD2BAA929FF1A7ECACE.

fn armor(bytes: &[u8], kind: &str) -> Result<Vec<u8>> {
    if bytes.len() > 16 * 1024 {
        return Err(Error::Limit);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Error::InvalidTarget)?;
    let begin = format!("-----BEGIN PGP {kind}-----");
    let end = format!("-----END PGP {kind}-----");
    let mut lines = text.lines();
    if lines.next() != Some(begin.as_str()) {
        return Err(Error::InvalidTarget);
    }
    // Armor headers are metadata, never authority. Require their blank terminator.
    loop {
        let line = lines.next().ok_or(Error::InvalidTarget)?;
        if line.is_empty() {
            break;
        }
        if !line.contains(':') {
            return Err(Error::InvalidTarget);
        }
    }
    let mut encoded = String::new();
    let mut ended = false;
    for line in lines.by_ref() {
        if line == end {
            ended = true;
            break;
        }
        if line.starts_with('=') {
            continue;
        } // cryptographic signature, not CRC, is authority
        if !line
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        {
            return Err(Error::InvalidTarget);
        }
        encoded.push_str(line);
    }
    if !ended || lines.any(|line| !line.is_empty()) {
        return Err(Error::InvalidTarget);
    }
    STANDARD.decode(encoded).map_err(|_| Error::InvalidTarget)
}

fn take<'a>(bytes: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    if count > bytes.len() {
        return Err(Error::InvalidTarget);
    }
    let (head, tail) = bytes.split_at(count);
    *bytes = tail;
    Ok(head)
}
fn byte(bytes: &mut &[u8]) -> Result<u8> {
    Ok(take(bytes, 1)?[0])
}
fn u16_be(bytes: &mut &[u8]) -> Result<usize> {
    let value = take(bytes, 2)?;
    Ok(u16::from_be_bytes([value[0], value[1]]) as usize)
}
fn packet<'a>(bytes: &mut &'a [u8]) -> Result<(u8, &'a [u8])> {
    let header = byte(bytes)?;
    if header & 0x80 == 0 {
        return Err(Error::InvalidTarget);
    }
    let (tag, count) = if header & 0x40 != 0 {
        let first = byte(bytes)?;
        let count = match first {
            0..=191 => first as usize,
            192..=223 => ((first as usize - 192) << 8) + byte(bytes)? as usize + 192,
            255 => {
                let n = take(bytes, 4)?;
                u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize
            }
            _ => return Err(Error::InvalidTarget), // no partial packets
        };
        (header & 0x3f, count)
    } else {
        let count = match header & 3 {
            0 => byte(bytes)? as usize,
            1 => u16_be(bytes)?,
            2 => {
                let n = take(bytes, 4)?;
                u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize
            }
            _ => return Err(Error::InvalidTarget),
        };
        ((header >> 2) & 15, count)
    };
    Ok((tag, take(bytes, count)?))
}
fn mpi<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let bits = u16_be(bytes)?;
    if bits == 0 || bits > 8192 {
        return Err(Error::InvalidTarget);
    }
    let value = take(bytes, bits.div_ceil(8))?;
    let actual = value.len() * 8 - value[0].leading_zeros() as usize;
    if actual != bits {
        return Err(Error::InvalidTarget);
    }
    Ok(value)
}
fn der(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut output = vec![tag];
    if value.len() < 128 {
        output.push(value.len() as u8);
    } else {
        let bytes = value.len().to_be_bytes();
        let start = bytes.iter().position(|b| *b != 0).unwrap();
        output.push(0x80 | (bytes.len() - start) as u8);
        output.extend_from_slice(&bytes[start..]);
    }
    output.extend_from_slice(value);
    output
}
fn integer(value: &[u8]) -> Vec<u8> {
    if value[0] & 0x80 != 0 {
        let mut positive = vec![0];
        positive.extend_from_slice(value);
        der(2, &positive)
    } else {
        der(2, value)
    }
}
fn public_key() -> Result<(Vec<u8>, usize)> {
    if super::digest(KEY) != KEY_SHA256 {
        return Err(Error::InvalidTarget);
    }
    let decoded = armor(KEY, "PUBLIC KEY BLOCK")?;
    let mut packets = decoded.as_slice();
    let (tag, mut key) = packet(&mut packets)?;
    if tag != 6 || byte(&mut key)? != 4 {
        return Err(Error::InvalidTarget);
    }
    take(&mut key, 4)?; // pinned creation timestamp
    if byte(&mut key)? != 1 {
        return Err(Error::InvalidTarget);
    }
    let modulus = mpi(&mut key)?;
    let exponent = mpi(&mut key)?;
    if !key.is_empty() || modulus.len() != 512 {
        return Err(Error::InvalidTarget);
    }
    let mut sequence = integer(modulus);
    sequence.extend(integer(exponent));
    Ok((der(0x30, &sequence), modulus.len()))
}
pub(super) fn verify(manifest: &[u8], signature: &[u8]) -> Result<()> {
    if manifest.len() > 64 * 1024 {
        return Err(Error::Limit);
    }
    let decoded = armor(signature, "SIGNATURE")?;
    let mut packets = decoded.as_slice();
    let (tag, body) = packet(&mut packets)?;
    if tag != 2 || !packets.is_empty() {
        return Err(Error::InvalidTarget);
    }
    let mut fields = body;
    if byte(&mut fields)? != 4 || byte(&mut fields)? != 0 || byte(&mut fields)? != 1 {
        return Err(Error::InvalidTarget);
    }
    let algorithm = match byte(&mut fields)? {
        8 => &RSA_PKCS1_2048_8192_SHA256,
        10 => &RSA_PKCS1_2048_8192_SHA512,
        _ => return Err(Error::InvalidTarget),
    };
    let hashed_size = u16_be(&mut fields)?;
    take(&mut fields, hashed_size)?;
    let hashed_end = body.len() - fields.len();
    let unhashed_size = u16_be(&mut fields)?;
    take(&mut fields, unhashed_size)?;
    take(&mut fields, 2)?; // advisory hash prefix; RSA verification checks full digest
    let signature = mpi(&mut fields)?;
    if !fields.is_empty() {
        return Err(Error::InvalidTarget);
    }
    let (key, modulus_bytes) = public_key()?;
    if signature.len() > modulus_bytes {
        return Err(Error::InvalidTarget);
    }
    let mut padded_signature = vec![0; modulus_bytes - signature.len()];
    padded_signature.extend_from_slice(signature);
    let mut signed = Vec::with_capacity(manifest.len() + hashed_end + 6);
    signed.extend_from_slice(manifest);
    signed.extend_from_slice(&body[..hashed_end]);
    signed.extend_from_slice(&[4, 255]);
    signed.extend_from_slice(&(hashed_end as u32).to_be_bytes());
    UnparsedPublicKey::new(algorithm, key)
        .verify(&signed, &padded_signature)
        .map_err(|_| Error::InvalidTarget)
}

#[cfg(test)]
mod tests {
    #[test]
    fn pinned_vendor_signature_verifies_and_tampering_fails() {
        // Public vendor release metadata ported with the ADE verifier. No
        // network or provider request is needed to test the ring port.
        let manifest = include_bytes!("fixtures/current-manifest.json");
        let signature = include_bytes!("fixtures/current-manifest.json.sig");
        super::verify(manifest, signature).unwrap();
        let mut changed = manifest.to_vec();
        changed[20] ^= 1;
        assert!(super::verify(&changed, signature).is_err());
        let mut changed = signature.to_vec();
        changed[60] ^= 1;
        assert!(super::verify(manifest, &changed).is_err());
        for length in [0, 1, 6, 100, signature.len() - 20] {
            assert!(super::verify(manifest, &signature[..length]).is_err());
        }
    }
}
