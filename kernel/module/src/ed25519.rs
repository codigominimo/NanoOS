//! Ed25519 (RFC 8032), ported from the public-domain TweetNaCl.
//!
//! The kernel only verifies, which handles public data.  Signing runs on the
//! build host with a development key and is not hardened against side channels.

use crate::sha512;

/// A field element modulo 2^255 - 19, in sixteen 16-bit limbs.
type Field = [i64; 16];
/// A curve point in extended coordinates.
type Point = [Field; 4];

const ZERO: Field = [0; 16];
const ONE: Field = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const D: Field = [
    0x78a3, 0x1359, 0x4dca, 0x75eb, 0xd8ab, 0x4141, 0x0a4d, 0x0070, 0xe898, 0x7779, 0x4079,
    0x8cc7, 0xfe73, 0x2b6f, 0x6cee, 0x5203,
];
const D2: Field = [
    0xf159, 0x26b2, 0x9b94, 0xebd6, 0xb156, 0x8283, 0x149a, 0x00e0, 0xd130, 0xeef3, 0x80f2,
    0x198e, 0xfce7, 0x56df, 0xd9dc, 0x2406,
];
const BASE_X: Field = [
    0xd51a, 0x8f25, 0x2d60, 0xc956, 0xa7b2, 0x9525, 0xc760, 0x692c, 0xdc5c, 0xfdd6, 0xe231,
    0xc0a4, 0x53fe, 0xcd6e, 0x36d3, 0x2169,
];
const BASE_Y: Field = [
    0x6658, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666,
    0x6666, 0x6666, 0x6666, 0x6666, 0x6666,
];
/// A square root of -1.
const ROOT: Field = [
    0xa0b0, 0x4a0e, 0x1b27, 0xc4ee, 0xe478, 0xad2f, 0x1806, 0x2f43, 0xd7a7, 0x3dfb, 0x0099,
    0x2b4d, 0xdf0b, 0x4fc1, 0x2480, 0x2b83,
];
/// Order of the base point, little endian.
const ORDER: [i64; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde,
    0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
];

fn carry(o: &mut Field) {
    for i in 0..16 {
        o[i] += 1 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += 38 * (c - 1);
        }
        o[i] -= c << 16;
    }
}

/// Swap `p` and `q` when `bit` is 1.
fn swap(p: &mut Field, q: &mut Field, bit: i64) {
    let mask = !(bit - 1);
    for (a, b) in p.iter_mut().zip(q.iter_mut()) {
        let t = mask & (*a ^ *b);
        *a ^= t;
        *b ^= t;
    }
}

fn pack_field(n: &Field) -> [u8; 32] {
    let mut t = *n;
    carry(&mut t);
    carry(&mut t);
    carry(&mut t);
    for _ in 0..2 {
        let mut m = ZERO;
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let borrow = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        swap(&mut t, &mut m, 1 - borrow);
    }
    let mut out = [0; 32];
    for i in 0..16 {
        out[2 * i] = t[i] as u8;
        out[2 * i + 1] = (t[i] >> 8) as u8;
    }
    out
}

fn unpack_field(n: &[u8]) -> Field {
    let mut o = ZERO;
    for i in 0..16 {
        o[i] = i64::from(n[2 * i]) + (i64::from(n[2 * i + 1]) << 8);
    }
    o[15] &= 0x7fff;
    o
}

fn parity(a: &Field) -> u8 {
    pack_field(a)[0] & 1
}

fn add(a: &Field, b: &Field) -> Field {
    core::array::from_fn(|i| a[i] + b[i])
}

fn sub(a: &Field, b: &Field) -> Field {
    core::array::from_fn(|i| a[i] - b[i])
}

fn mul(a: &Field, b: &Field) -> Field {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = ZERO;
    o.copy_from_slice(&t[..16]);
    carry(&mut o);
    carry(&mut o);
    o
}

fn square(a: &Field) -> Field {
    mul(a, a)
}

fn invert(i: &Field) -> Field {
    let mut c = *i;
    for a in (0..=253).rev() {
        c = square(&c);
        if a != 2 && a != 4 {
            c = mul(&c, i);
        }
    }
    c
}

fn pow2523(i: &Field) -> Field {
    let mut c = *i;
    for a in (0..=250).rev() {
        c = square(&c);
        if a != 1 {
            c = mul(&c, i);
        }
    }
    c
}

fn point_add(p: &mut Point, q: &Point) {
    let a = mul(&sub(&p[1], &p[0]), &sub(&q[1], &q[0]));
    let b = mul(&add(&p[0], &p[1]), &add(&q[0], &q[1]));
    let c = mul(&mul(&p[3], &q[3]), &D2);
    let d = mul(&p[2], &q[2]);
    let d = add(&d, &d);
    let e = sub(&b, &a);
    let f = sub(&d, &c);
    let g = add(&d, &c);
    let h = add(&b, &a);
    *p = [mul(&e, &f), mul(&h, &g), mul(&g, &f), mul(&e, &h)];
}

fn point_swap(p: &mut Point, q: &mut Point, bit: i64) {
    for (a, b) in p.iter_mut().zip(q.iter_mut()) {
        swap(a, b, bit);
    }
}

fn pack_point(p: &Point) -> [u8; 32] {
    let inverse = invert(&p[2]);
    let x = mul(&p[0], &inverse);
    let y = mul(&p[1], &inverse);
    let mut out = pack_field(&y);
    out[31] ^= parity(&x) << 7;
    out
}

fn scalar_mult(mut q: Point, scalar: &[u8]) -> Point {
    let mut p = [ZERO, ONE, ONE, ZERO];
    for i in (0..256).rev() {
        let bit = i64::from((scalar[i / 8] >> (i & 7)) & 1);
        point_swap(&mut p, &mut q, bit);
        point_add(&mut q, &p);
        let copy = p;
        point_add(&mut p, &copy);
        point_swap(&mut p, &mut q, bit);
    }
    p
}

fn scalar_base(scalar: &[u8]) -> Point {
    scalar_mult([BASE_X, BASE_Y, ONE, mul(&BASE_X, &BASE_Y)], scalar)
}

/// Reduce a 512-bit number modulo the group order.
fn reduce_wide(x: &mut [i64; 64]) -> [u8; 32] {
    for i in (32..64).rev() {
        let mut c = 0;
        for j in (i - 32)..(i - 12) {
            x[j] += c - 16 * x[i] * ORDER[j - (i - 32)];
            c = (x[j] + 128) >> 8;
            x[j] -= c << 8;
        }
        x[i - 12] += c;
        x[i] = 0;
    }
    let mut c = 0;
    for j in 0..32 {
        x[j] += c - (x[31] >> 4) * ORDER[j];
        c = x[j] >> 8;
        x[j] &= 255;
    }
    for j in 0..32 {
        x[j] -= c * ORDER[j];
    }
    let mut out = [0; 32];
    for i in 0..32 {
        x[i + 1] += x[i] >> 8;
        out[i] = x[i] as u8;
    }
    out
}

fn hash_scalar(parts: &[&[u8]]) -> [u8; 32] {
    let digest = sha512::digest(parts);
    let mut x: [i64; 64] = core::array::from_fn(|i| i64::from(digest[i]));
    reduce_wide(&mut x)
}

/// Whether a little-endian scalar is below the group order.  Larger values
/// would give a second valid encoding of the same signature.
fn canonical(scalar: &[u8]) -> bool {
    for i in (0..32).rev() {
        let (value, limit) = (i64::from(scalar[i]), ORDER[i]);
        if value != limit {
            return value < limit;
        }
    }
    false
}

/// Decode a public key and negate it, or `None` if it is not on the curve.
fn unpack_negated(key: &[u8; 32]) -> Option<Point> {
    let y = unpack_field(key);
    let y2 = square(&y);
    let num = sub(&y2, &ONE);
    let den = add(&ONE, &mul(&y2, &D));
    let den2 = square(&den);
    let den4 = square(&den2);
    let den6 = mul(&den4, &den2);
    let mut t = mul(&mul(&den6, &num), &den);
    t = pow2523(&t);
    t = mul(&mul(&mul(&t, &num), &den), &den);
    let mut x = mul(&t, &den);
    let check = mul(&square(&x), &den);
    if pack_field(&check) != pack_field(&num) {
        x = mul(&x, &ROOT);
    }
    let check = mul(&square(&x), &den);
    if pack_field(&check) != pack_field(&num) {
        return None;
    }
    if parity(&x) == key[31] >> 7 {
        x = sub(&ZERO, &x);
    }
    Some([x, y, ONE, mul(&x, &y)])
}

/// Whether `signature` over `message` was made by the owner of `key`.
pub fn verify(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let (r, s) = signature.split_at(32);
    // An all-zero key is the "no key configured" value and signs nothing.
    if *key == [0; 32] || !canonical(s) {
        return false;
    }
    let Some(negated) = unpack_negated(key) else {
        return false;
    };
    let h = hash_scalar(&[r, key, message]);
    let mut point = scalar_mult(negated, &h);
    point_add(&mut point, &scalar_base(s));
    pack_point(&point) == r
}

fn expand(seed: &[u8; 32]) -> ([u8; 64], [u8; 32]) {
    let mut secret = sha512::digest(&[seed]);
    secret[0] &= 248;
    secret[31] &= 127;
    secret[31] |= 64;
    let public = pack_point(&scalar_base(&secret[..32]));
    (secret, public)
}

pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    expand(seed).1
}

pub fn sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
    let (secret, public) = expand(seed);
    let nonce = hash_scalar(&[&secret[32..], message]);
    let r = pack_point(&scalar_base(&nonce));
    let h = hash_scalar(&[&r, &public, message]);
    let mut x = [0i64; 64];
    for i in 0..32 {
        x[i] = i64::from(nonce[i]);
    }
    for i in 0..32 {
        for j in 0..32 {
            x[i + j] += i64::from(h[i]) * i64::from(secret[j]);
        }
    }
    let mut signature = [0; 64];
    signature[..32].copy_from_slice(&r);
    signature[32..].copy_from_slice(&reduce_wide(&mut x));
    signature
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(text: &str) -> [u8; N] {
        assert_eq!(text.len(), N * 2);
        core::array::from_fn(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
    }

    fn check(seed: &str, public: &str, message: &[u8], signature: &str) {
        let seed = hex::<32>(seed);
        let public = hex::<32>(public);
        let signature = hex::<64>(signature);
        assert_eq!(public_key(&seed), public);
        assert_eq!(sign(&seed, message), signature);
        assert!(verify(&public, message, &signature));
    }

    /// RFC 8032 section 7.1, tests 1 and 2.
    #[test]
    fn matches_the_rfc_vectors() {
        check(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            b"",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        );
        check(
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            &[0x72],
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        );
    }

    #[test]
    fn rejects_anything_altered() {
        let seed = [7; 32];
        let key = public_key(&seed);
        let message = [1, 2, 3, 4];
        let good = sign(&seed, &message);
        assert!(verify(&key, &message, &good));
        assert!(!verify(&key, &[1, 2, 3, 5], &good));
        assert!(!verify(&public_key(&[8; 32]), &message, &good));
        assert!(!verify(&[0; 32], &message, &good));
        for at in [0, 31, 32, 63] {
            let mut bad = good;
            bad[at] ^= 1;
            assert!(!verify(&key, &message, &bad));
        }
        // The same scalar plus the group order must not verify.
        let mut malleable = good;
        let mut carried = 0;
        for i in 0..32 {
            let sum = i64::from(malleable[32 + i]) + ORDER[i] + carried;
            malleable[32 + i] = sum as u8;
            carried = sum >> 8;
        }
        assert!(!verify(&key, &message, &malleable));
    }
}
