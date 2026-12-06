//! GF(2^8) arithmetic for the systematic Reed-Solomon erasure code.
//!
//! Uses the AES field polynomial `x^8 + x^4 + x^3 + x + 1` (0x11d) with generator 2.

const POLY: u8 = 0x1d;

const EXP: [u8; 512] = {
    let mut exp = [0u8; 512];
    let mut x: u8 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x;
        let carry = x & 0x80;
        x <<= 1;
        if carry != 0 {
            x ^= POLY;
        }
        i += 1;
    }
    let mut j = 255usize;
    while j < 512 {
        exp[j] = exp[j - 255];
        j += 1;
    }
    exp
};

const LOG: [u8; 256] = {
    let mut log = [0u8; 256];
    let mut i = 0usize;
    while i < 255 {
        log[EXP[i] as usize] = i as u8;
        i += 1;
    }
    log
};

#[inline]
pub fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        EXP[LOG[a as usize] as usize + LOG[b as usize] as usize]
    }
}

#[inline]
pub fn inv(a: u8) -> u8 {
    debug_assert!(a != 0);
    EXP[255 - LOG[a as usize] as usize]
}

/// `field.exp(m)` == 2^m in the field, for `m < 255`.
#[inline]
pub fn exp(m: u8) -> u8 {
    EXP[m as usize]
}

/// `base^power` in the field.
pub fn pow(base: u8, mut power: usize) -> u8 {
    let mut acc = 1u8;
    let mut factor = base;
    while power > 0 {
        if power & 1 == 1 {
            acc = mul(acc, factor);
        }
        factor = mul(factor, factor);
        power >>= 1;
    }
    acc
}

/// Invert a square matrix over GF(2^8). Returns `None` when singular.
pub fn invert(matrix: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let n = matrix.len();
    if n == 0 || matrix.iter().any(|row| row.len() != n) {
        return None;
    }
    let mut aug: Vec<Vec<u8>> = Vec::with_capacity(n);
    for (i, row) in matrix.iter().enumerate() {
        let mut extended = Vec::with_capacity(2 * n);
        extended.extend_from_slice(row);
        for j in 0..n {
            extended.push(if i == j { 1 } else { 0 });
        }
        aug.push(extended);
    }
    for col in 0..n {
        let pivot = (col..n).find(|&row| aug[row][col] != 0)?;
        aug.swap(col, pivot);
        let inv_pivot = inv(aug[col][col]);
        for value in aug[col].iter_mut().skip(col) {
            *value = mul(*value, inv_pivot);
        }
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = aug[row][col];
            if factor == 0 {
                continue;
            }
            for k in col..2 * n {
                let term = mul(aug[col][k], factor);
                aug[row][k] ^= term;
            }
        }
    }
    let mut out = Vec::with_capacity(n);
    for row in aug {
        out.push(row[n..].to_vec());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_inverse() {
        for value in 1..=255u8 {
            assert_eq!(mul(value, inv(value)), 1);
        }
    }

    #[test]
    fn matrix_inverse_roundtrip() {
        let matrix = vec![
            vec![1u8, 2, 3],
            vec![4, 5, 6],
            vec![7, 8, 10],
        ];
        let inv = invert(&matrix).expect("invertible");
        // matrix * inv == identity
        for i in 0..3 {
            for j in 0..3 {
                let mut acc = 0u8;
                for k in 0..3 {
                    acc ^= mul(matrix[i][k], inv[k][j]);
                }
                assert_eq!(acc, if i == j { 1 } else { 0 });
            }
        }
    }
}
