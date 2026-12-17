//! Systematic Reed-Solomon erasure code over GF(2^8) with a Cauchy parity matrix.
//!
//! A block has `k` data shards and `m` parity shards of equal length (`k + m <= 255`). Any `k` of the `k + m`
//! shards rebuild the data: the generator matrix is [I; C] with C[i][j] = 1 / (x_i + y_j), x_i = i, y_j = m + j,
//! and every square submatrix of a Cauchy matrix is invertible, so every choice of k rows of [I; C] is too.
//!
//! Speed: one 256-byte multiplication row per coefficient, so encoding costs about `m` table lookups per data
//! byte. A 1080p P frame (~35 shards) with 20 % parity is a few tenths of a millisecond.
use crate::lang::t;
use std::sync::OnceLock;

pub const MAX_SHARDS: usize = 255;

struct Tables {
    exp: [u8; 512],
    log: [u8; 256],
    mul: Vec<[u8; 256]>,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u16 = 1;
        for (i, e) in exp.iter_mut().enumerate().take(255) {
            *e = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11D;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        let mut mul = vec![[0u8; 256]; 256];
        for a in 1..256usize {
            for b in 1..256usize {
                mul[a][b] = exp[log[a] as usize + log[b] as usize];
            }
        }
        Tables { exp, log, mul }
    })
}

#[inline]
pub fn gf_mul(a: u8, b: u8) -> u8 {
    tables().mul[a as usize][b as usize]
}

#[inline]
pub fn gf_inv(a: u8) -> u8 {
    debug_assert!(a != 0);
    let t = tables();
    t.exp[255 - t.log[a as usize] as usize]
}

/// dst ^= c * src (byte-wise in GF(256)).
#[inline]
fn mul_add(dst: &mut [u8], src: &[u8], c: u8) {
    if c == 0 {
        return;
    }
    if c == 1 {
        for (d, s) in dst.iter_mut().zip(src) {
            *d ^= *s;
        }
        return;
    }
    let row = &tables().mul[c as usize];
    for (d, s) in dst.iter_mut().zip(src) {
        *d ^= row[*s as usize];
    }
}

/// Row `r` of the generator matrix restricted to data column `j`.
fn gen(k: usize, m: usize, r: usize, j: usize) -> u8 {
    if r < k {
        (r == j) as u8
    } else {
        let x = (r - k) as u8;
        let y = (m + j) as u8;
        gf_inv(x ^ y)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FecError {
    BadShape,
    NotEnoughShards { have: usize, need: usize },
    Singular,
}

impl std::fmt::Display for FecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FecError::BadShape => f.write_str(t("geçersiz FEC blok biçimi", "invalid FEC block shape")),
            FecError::NotEnoughShards { have, need } => f.write_str(&crate::tf!("{have} parça var, {need} gerekli", "{have} shards, {need} needed")),
            FecError::Singular => f.write_str(t("FEC matrisi tekil", "FEC matrix is singular")),
        }
    }
}

impl std::error::Error for FecError {}

/// Computes `m` parity shards for `data` (all the same length).
pub fn encode(data: &[&[u8]], m: usize) -> Result<Vec<Vec<u8>>, FecError> {
    let k = data.len();
    if k == 0 || k + m > MAX_SHARDS {
        return Err(FecError::BadShape);
    }
    let len = data[0].len();
    if data.iter().any(|d| d.len() != len) {
        return Err(FecError::BadShape);
    }
    let mut out = vec![vec![0u8; len]; m];
    for (i, p) in out.iter_mut().enumerate() {
        for (j, d) in data.iter().enumerate() {
            mul_add(p, d, gen(k, m, k + i, j));
        }
    }
    Ok(out)
}

/// Rebuilds the missing data shards in place. `shards` has `k + m` slots (data first, then parity); `None` = lost.
/// Returns how many data shards were rebuilt.
pub fn reconstruct(shards: &mut [Option<Vec<u8>>], k: usize) -> Result<usize, FecError> {
    let n = shards.len();
    if k == 0 || k > n || n > MAX_SHARDS {
        return Err(FecError::BadShape);
    }
    let m = n - k;
    let missing: Vec<usize> = (0..k).filter(|&j| shards[j].is_none()).collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let have: Vec<usize> = (0..n).filter(|&r| shards[r].is_some()).collect();
    if have.len() < k {
        return Err(FecError::NotEnoughShards { have: have.len(), need: k });
    }
    let len = shards[have[0]].as_ref().map(|s| s.len()).unwrap_or(0);
    if have.iter().any(|&r| shards[r].as_ref().map(|s| s.len()) != Some(len)) {
        return Err(FecError::BadShape);
    }
    // data rows first: fewer non-trivial coefficients
    let rows: Vec<usize> = have.iter().copied().take(k).collect();
    // A = generator rows for the chosen shards (k x k); solve A * data = received
    let mut a: Vec<Vec<u8>> = rows.iter().map(|&r| (0..k).map(|j| gen(k, m, r, j)).collect()).collect();
    let mut inv: Vec<Vec<u8>> = (0..k).map(|i| (0..k).map(|j| (i == j) as u8).collect()).collect();
    // Gauss-Jordan
    for col in 0..k {
        let pivot = (col..k).find(|&r| a[r][col] != 0).ok_or(FecError::Singular)?;
        a.swap(col, pivot);
        inv.swap(col, pivot);
        let p = gf_inv(a[col][col]);
        for j in 0..k {
            a[col][j] = gf_mul(a[col][j], p);
            inv[col][j] = gf_mul(inv[col][j], p);
        }
        for r in 0..k {
            if r != col && a[r][col] != 0 {
                let f = a[r][col];
                for j in 0..k {
                    let (av, iv) = (gf_mul(f, a[col][j]), gf_mul(f, inv[col][j]));
                    a[r][j] ^= av;
                    inv[r][j] ^= iv;
                }
            }
        }
    }
    // data_j = sum_r inv[j][r] * received(rows[r]); only for the missing j
    let mut rebuilt = Vec::with_capacity(missing.len());
    for &j in &missing {
        let mut out = vec![0u8; len];
        for (r, &row) in rows.iter().enumerate() {
            if let Some(src) = shards[row].as_deref() {
                mul_add(&mut out, src, inv[j][r]);
            }
        }
        rebuilt.push((j, out));
    }
    let count = rebuilt.len();
    for (j, v) in rebuilt {
        shards[j] = Some(v);
    }
    Ok(count)
}

/// Parity shards for `k` data shards at `ratio` (0.0 = none): at least one when the ratio is positive, never more
/// than the code allows.
pub fn parity_count(k: usize, ratio: f32) -> usize {
    if ratio <= 0.0 || k == 0 {
        return 0;
    }
    let m = (k as f32 * ratio).ceil() as usize;
    m.clamp(1, MAX_SHARDS - k)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small deterministic generator so the tests need no crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next() as u8).collect()
        }
    }

    #[test]
    fn field_basics() {
        for a in 1..=255u8 {
            assert_eq!(gf_mul(a, gf_inv(a)), 1, "a * a^-1 = 1 for {a}");
            assert_eq!(gf_mul(a, 1), a);
            assert_eq!(gf_mul(a, 0), 0);
        }
        assert_eq!(gf_mul(2, 0x80), 0x1D, "x * x^7 wraps through the polynomial 0x11D");
    }

    fn roundtrip(k: usize, m: usize, lose: &[usize], seed: u64) -> Result<(), FecError> {
        let mut rng = Lcg(seed);
        let data: Vec<Vec<u8>> = (0..k).map(|_| rng.bytes(97)).collect();
        let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
        let parity = encode(&refs, m)?;
        let mut shards: Vec<Option<Vec<u8>>> = data.iter().cloned().chain(parity).map(Some).collect();
        for &i in lose {
            shards[i] = None;
        }
        reconstruct(&mut shards, k)?;
        for j in 0..k {
            assert_eq!(shards[j].as_ref().unwrap(), &data[j], "k={k} m={m} lost={lose:?}");
        }
        Ok(())
    }

    #[test]
    fn any_m_losses_are_repaired() {
        // every pattern of up to m losses for small blocks
        for k in 1..=6 {
            for m in 1..=3 {
                let n = k + m;
                for mask in 0u32..(1 << n) {
                    if mask.count_ones() as usize > m {
                        continue;
                    }
                    let lose: Vec<usize> = (0..n).filter(|i| mask & (1 << i) != 0).collect();
                    roundtrip(k, m, &lose, mask as u64 + 1).unwrap();
                }
            }
        }
    }

    #[test]
    fn big_blocks_and_random_patterns() {
        let mut rng = Lcg(42);
        for &(k, m) in &[(64, 13), (64, 32), (40, 4), (200, 55), (1, 1)] {
            for _ in 0..20 {
                let n = k + m;
                let mut idx: Vec<usize> = (0..n).collect();
                for i in (1..n).rev() {
                    idx.swap(i, rng.next() as usize % (i + 1));
                }
                let lose = &idx[..m];
                roundtrip(k, m, lose, rng.next()).unwrap();
            }
        }
    }

    #[test]
    fn too_many_losses_are_reported() {
        assert_eq!(roundtrip(10, 2, &[0, 1, 2], 1), Err(FecError::NotEnoughShards { have: 9, need: 10 }));
        assert_eq!(encode(&[], 2).unwrap_err(), FecError::BadShape);
        assert_eq!(encode(&[&[1, 2], &[3]], 1).unwrap_err(), FecError::BadShape);
        let big: Vec<Vec<u8>> = vec![vec![0u8; 4]; 250];
        let refs: Vec<&[u8]> = big.iter().map(|d| d.as_slice()).collect();
        assert_eq!(encode(&refs, 10).unwrap_err(), FecError::BadShape);
    }

    #[test]
    fn nothing_lost_is_a_no_op() {
        let data = [vec![1u8, 2, 3], vec![4, 5, 6]];
        let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
        let p = encode(&refs, 1).unwrap();
        let mut shards = vec![Some(data[0].clone()), Some(data[1].clone()), Some(p[0].clone())];
        assert_eq!(reconstruct(&mut shards, 2).unwrap(), 0);
    }

    #[test]
    fn parity_counts() {
        assert_eq!(parity_count(30, 0.0), 0);
        assert_eq!(parity_count(30, 0.1), 3);
        assert_eq!(parity_count(1, 0.05), 1, "a positive ratio always gives one parity shard");
        assert_eq!(parity_count(250, 0.5), 5, "capped at the field size");
        assert_eq!(parity_count(0, 0.5), 0);
    }

    #[test]
    fn encoding_is_fast_enough() {
        // 64 data + 13 parity of 1200 bytes (a big block at 20 %) must stay well below a frame interval in release
        let data: Vec<Vec<u8>> = (0..64).map(|i| vec![i as u8; 1200]).collect();
        let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
        let t = std::time::Instant::now();
        for _ in 0..10 {
            encode(&refs, 13).unwrap();
        }
        let per = t.elapsed() / 10;
        assert!(per.as_millis() < 20, "one block took {per:?}");
    }
}
