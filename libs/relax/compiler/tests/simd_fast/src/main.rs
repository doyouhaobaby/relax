use std::hint::black_box;

#[relax_api::simd(fast)]
#[inline(never)]
fn dot_f32(a: &[f32], b: &[f32], n: usize, mut acc: f32) -> f32 {
    for i in 0..n {
        acc += a[i] * b[i];
    }
    acc
}

#[relax_api::simd(fast)]
#[inline(never)]
fn dot_f64(a: &[f64], b: &[f64], n: usize, mut acc: f64) -> f64 {
    for i in 0..n {
        acc += a[i] * b[i];
    }
    acc
}

#[relax_api::simd(fast)]
#[inline(never)]
fn sum_sq_f32(a: &[f32], n: usize, mut acc: f32) -> f32 {
    for i in 0..n {
        acc += a[i] * a[i];
    }
    acc
}

#[relax_api::simd(fast)]
#[inline(never)]
fn two_sums(a: &[f32], b: &[f32], n: usize) -> (f32, f32) {
    let (mut sum, mut dot) = (1.5, -0.75);
    for i in 0..n {
        sum += a[i];
        dot -= a[i] * b[i];
    }
    (sum, dot)
}

#[relax_api::simd(fast)]
#[inline(never)]
fn fir_f32(samples: &[f32], taps: &[f32]) -> f32 {
    let mut acc = 0.125;
    for i in 0..taps.len() {
        acc += samples[i] * taps[i];
    }
    acc
}

#[relax_api::simd(fast)]
#[inline(never)]
fn fast_scalar(a: f64, b: f64, c: f64) -> f64 {
    a * b + c
}

#[relax_api::simd(fast)]
#[inline(never)]
fn reciprocal(x: f64) -> f64 {
    x / 3.0
}

#[inline(always)]
fn strict_helper(a: f64, b: f64, c: f64) -> f64 {
    a * b + c
}

#[relax_api::simd(fast)]
#[inline(never)]
fn calls_strict(a: f64, b: f64, c: f64) -> f64 {
    strict_helper(a, b, c)
}

#[inline(never)]
fn strict_ops(x: f64, y: f64, z: f64) -> [u64; 3] {
    [(x * y + z).to_bits(), (x / 3.0).to_bits(), (x * 0.0).to_bits()]
}

#[inline(never)]
fn strict_dot(a: &[f32], b: &[f32], n: usize, mut acc: f32) -> f32 {
    for i in 0..n {
        acc += a[i] * b[i];
    }
    acc
}

fn check_results() -> u64 {
    let mut strict_bits = 0u64;
    let a: Vec<_> = (0..1025).map(|i| (i % 23 + 1) as f32 / 27.0).collect();
    let b: Vec<_> = (0..1025).map(|i| (i % 37 + 1) as f32 / 31.0).collect();
    let x: Vec<_> = a.iter().map(|&x| f64::from(x)).collect();
    let y: Vec<_> = b.iter().map(|&x| f64::from(x)).collect();
    let taps = [0.125, 0.75, -0.2, 0.5, 0.25, 0.4, 0.1, 0.375];
    for n in [0, 1, 2, 3, 5, 17, 1025] {
        let mut d = 0.75f32;
        let mut dd = 0.75f64;
        let mut sq = -0.25;
        let (mut sum, mut neg) = (1.5, -0.75);
        for i in 0..n {
            let p = black_box(a[i] * b[i]);
            d += p;
            dd += black_box(x[i] * y[i]);
            sq += black_box(a[i] * a[i]);
            sum += a[i];
            neg -= p;
        }
        let near = |v: f32, r: f32| (v - r).abs() <= 1e-4 * r.abs();
        let dot_bits = strict_dot(&a, &b, n, 0.75).to_bits();
        assert_eq!(dot_bits, d.to_bits());
        strict_bits = strict_bits.rotate_left(11) ^ u64::from(dot_bits);
        assert!(near(dot_f32(&a, &b, n, 0.75), d));
        assert!((dot_f64(&x, &y, n, 0.75) - dd).abs() <= 1e-11 * dd.abs());
        assert!(near(sum_sq_f32(&a, n, -0.25), sq));
        let (s, t) = two_sums(&a, &b, n);
        assert!(near(s, sum) && near(t, neg));
    }
    let expect = (0..8).fold(0.125f32, |s, i| s + black_box(a[i] * taps[i]));
    assert!((fir_f32(&a, &taps) - expect).abs() <= 1e-4 * expect.abs());
    let (u, v) = (1.0 + f64::EPSILON, 1.0 - f64::EPSILON);
    assert_eq!(calls_strict(black_box(u), v, -1.0).to_bits(), 0);
    assert!(fast_scalar(u, v, -1.0).abs() <= f64::EPSILON);
    assert!((reciprocal(black_box(7.0)) - 7.0 / 3.0).abs() <= 1e-15);
    for x in [-0.0, 0.0, 1.0, u, f64::NAN, f64::INFINITY] {
        // A folded invalid operation can choose a different NaN sign than
        // the target instruction. Both sides here measure runtime arithmetic.
        let x = black_box(x);
        let separate = black_box(x * v) - 1.0;
        let bits = strict_ops(x, v, -1.0);
        assert_eq!(bits, [separate.to_bits(), (x / 3.0).to_bits(), (x * black_box(0.0)).to_bits()]);
        for word in bits {
            strict_bits = strict_bits.rotate_left(11) ^ word;
        }
    }
    strict_bits
}

fn main() {
    println!("| strict {:016x}", check_results());
}

#[test]
fn strict_and_opted_in_results() {
    check_results();
    let a = [1.0; 17];
    assert!(std::panic::catch_unwind(|| dot_f32(&a, &a[..16], 17, 0.0)).is_err());
}
