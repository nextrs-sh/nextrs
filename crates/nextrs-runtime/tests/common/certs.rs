//! A test certificate authority: ECDSA P-256 keys from ring, X.509 encoded
//! by hand, so tests control names, SANs, validity and the CA flag without
//! committed key material or an external tool. Nothing here is used
//! outside tests.
#![allow(dead_code)]

use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

pub enum San {
    Dns(&'static str),
    Ip(IpAddr),
}

/// A certificate with its PKCS#8 private key, both DER.
pub struct Issued {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

impl Issued {
    pub fn cert_pem(&self) -> String {
        pem("CERTIFICATE", &self.cert)
    }

    pub fn key_pem(&self) -> String {
        pem("PRIVATE KEY", &self.key)
    }
}

pub struct Ca {
    name: String,
    pair: EcdsaKeyPair,
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

/// Validity window, seconds since the epoch.
#[derive(Clone, Copy)]
pub struct Validity {
    pub not_before: u64,
    pub not_after: u64,
}

impl Validity {
    pub fn now_for(days: u64) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        Self {
            not_before: now - 3600,
            not_after: now + days * 86_400,
        }
    }

    pub fn expired() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        Self {
            not_before: now - 30 * 86_400,
            not_after: now - 86_400,
        }
    }
}

impl Ca {
    pub fn new(name: &str) -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let tbs = tbs_certificate(
            1,
            name,
            name,
            Validity::now_for(3),
            pair.public_key().as_ref(),
            &[],
            true,
            None,
        );
        let cert = sign(&pair, &tbs);
        Self {
            name: name.to_owned(),
            pair,
            cert,
            key: pkcs8.as_ref().to_vec(),
        }
    }

    pub fn cert_pem(&self) -> String {
        pem("CERTIFICATE", &self.cert)
    }

    /// A server certificate for `cn` with the given SANs.
    pub fn issue(&self, cn: &str, sans: &[San], validity: Validity) -> Issued {
        self.issue_with(cn, sans, validity, Eku::Server)
    }

    /// A client certificate (for mTLS tests).
    pub fn issue_client(&self, cn: &str) -> Issued {
        self.issue_with(cn, &[], Validity::now_for(3), Eku::Client)
    }

    fn issue_with(&self, cn: &str, sans: &[San], validity: Validity, eku: Eku) -> Issued {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tbs = tbs_certificate(
            serial,
            &self.name,
            cn,
            validity,
            pair.public_key().as_ref(),
            sans,
            false,
            Some(eku),
        );
        Issued {
            cert: sign(&self.pair, &tbs),
            key: pkcs8.as_ref().to_vec(),
        }
    }
}

/// A self-signed server certificate (no CA).
pub fn self_signed(cn: &str, sans: &[San]) -> Issued {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let tbs = tbs_certificate(
        7,
        cn,
        cn,
        Validity::now_for(3),
        pair.public_key().as_ref(),
        sans,
        false,
        Some(Eku::Server),
    );
    Issued {
        cert: sign(&pair, &tbs),
        key: pkcs8.as_ref().to_vec(),
    }
}

#[derive(Clone, Copy)]
enum Eku {
    Server,
    Client,
}

// --- DER encoding ------------------------------------------------------------

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let first = bytes.iter().position(|b| *b != 0).unwrap();
        out.push(0x80 | (bytes.len() - first) as u8);
        out.extend_from_slice(&bytes[first..]);
    }
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn set(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x31, &parts.concat())
}

fn oid(bytes: &[u8]) -> Vec<u8> {
    tlv(0x06, bytes)
}

fn integer(value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|b| *b != 0).unwrap_or(7);
    let mut content = bytes[first..].to_vec();
    if content[0] & 0x80 != 0 {
        content.insert(0, 0);
    }
    tlv(0x02, &content)
}

fn utf8(text: &str) -> Vec<u8> {
    tlv(0x0c, text.as_bytes())
}

fn boolean(value: bool) -> Vec<u8> {
    tlv(0x01, &[if value { 0xff } else { 0 }])
}

fn octet(content: &[u8]) -> Vec<u8> {
    tlv(0x04, content)
}

fn bit_string(content: &[u8]) -> Vec<u8> {
    let mut with_unused = vec![0];
    with_unused.extend_from_slice(content);
    tlv(0x03, &with_unused)
}

fn explicit(n: u8, content: &[u8]) -> Vec<u8> {
    tlv(0xa0 | n, content)
}

/// UTCTime (years 1950..2049) or GeneralizedTime otherwise.
fn time(secs: u64) -> Vec<u8> {
    let (year, month, day, hour, minute, second) = civil(secs);
    if (1950..2050).contains(&year) {
        tlv(
            0x17,
            format!(
                "{:02}{month:02}{day:02}{hour:02}{minute:02}{second:02}Z",
                year % 100
            )
            .as_bytes(),
        )
    } else {
        tlv(
            0x18,
            format!("{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}Z").as_bytes(),
        )
    }
}

/// Days since the epoch to a civil date (Howard Hinnant's algorithm).
fn civil(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_SAN: &[u8] = &[0x55, 0x1d, 0x11];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
const OID_CLIENT_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02];

fn name(cn: &str) -> Vec<u8> {
    seq(&[set(&[seq(&[oid(OID_CN), utf8(cn)])])])
}

fn extension(id: &[u8], critical: bool, value: Vec<u8>) -> Vec<u8> {
    let mut parts = vec![oid(id)];
    if critical {
        parts.push(boolean(true));
    }
    parts.push(octet(&value));
    seq(&parts)
}

#[allow(clippy::too_many_arguments)]
fn tbs_certificate(
    serial: u64,
    issuer: &str,
    subject: &str,
    validity: Validity,
    public_key: &[u8],
    sans: &[San],
    is_ca: bool,
    eku: Option<Eku>,
) -> Vec<u8> {
    let spki = seq(&[
        seq(&[oid(OID_EC_PUBLIC_KEY), oid(OID_PRIME256V1)]),
        bit_string(public_key),
    ]);
    let mut extensions = Vec::new();
    if is_ca {
        extensions.push(extension(
            OID_BASIC_CONSTRAINTS,
            true,
            seq(&[boolean(true)]),
        ));
        // keyCertSign | cRLSign.
        extensions.push(extension(OID_KEY_USAGE, true, tlv(0x03, &[0x01, 0x06])));
    } else {
        extensions.push(extension(OID_BASIC_CONSTRAINTS, true, seq(&[])));
        // digitalSignature.
        extensions.push(extension(OID_KEY_USAGE, true, tlv(0x03, &[0x07, 0x80])));
    }
    if let Some(eku) = eku {
        let purpose = match eku {
            Eku::Server => OID_SERVER_AUTH,
            Eku::Client => OID_CLIENT_AUTH,
        };
        extensions.push(extension(OID_EXT_KEY_USAGE, false, seq(&[oid(purpose)])));
    }
    if !sans.is_empty() {
        let names: Vec<Vec<u8>> = sans
            .iter()
            .map(|san| match san {
                San::Dns(d) => tlv(0x82, d.as_bytes()),
                San::Ip(IpAddr::V4(ip)) => tlv(0x87, &ip.octets()),
                San::Ip(IpAddr::V6(ip)) => tlv(0x87, &ip.octets()),
            })
            .collect();
        extensions.push(extension(OID_SAN, false, seq(&names)));
    }
    seq(&[
        explicit(0, &integer(2)),
        integer(serial),
        seq(&[oid(OID_ECDSA_SHA256)]),
        name(issuer),
        seq(&[time(validity.not_before), time(validity.not_after)]),
        name(subject),
        spki,
        explicit(3, &seq(&extensions)),
    ])
}

fn sign(pair: &EcdsaKeyPair, tbs: &[u8]) -> Vec<u8> {
    let signature = pair.sign(&SystemRandom::new(), tbs).unwrap();
    seq(&[
        tbs.to_vec(),
        seq(&[oid(OID_ECDSA_SHA256)]),
        bit_string(signature.as_ref()),
    ])
}

pub fn pem(label: &str, der: &[u8]) -> String {
    let body = base64(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Keeps the `Duration` import used when validity windows are built from
/// durations in tests.
pub fn days(n: u64) -> Duration {
    Duration::from_secs(n * 86_400)
}
