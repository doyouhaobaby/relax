//! The simd(fast) contract is local to a function. In particular AVX2 does
//! not imply FMA3, and a clobbered factor cannot be read again at the add.
use relax_backend::rir::*;
use relax_base::hints::RelaxHints;
use relax_codegen::loops::vectorize_reductions;
use relax_session::Options;

#[test]
fn contract_only_with_permission_hardware_and_live_factors() {
    for (target, fast, fma, avx, clobber, expect) in [
        ("x86_64-unknown-linux-gnu", false, true, true, false, false),
        ("x86_64-unknown-linux-gnu", true, false, true, false, false),
        ("x86_64-unknown-linux-gnu", true, true, false, false, false),
        ("x86_64-unknown-linux-gnu", true, true, true, true, false),
        ("x86_64-unknown-linux-gnu", true, true, true, false, true),
        ("aarch64-apple-darwin", true, false, false, false, true),
    ] {
        let mut opts = Options::default();
        opts.target = target.into();
        opts.cpu.avx2 = true;
        opts.cpu.avx = avx;
        opts.cpu.fma = fma;
        for (vector, cls) in [(false, Cls::F64), (true, Cls::V128)] {
            for (op, reverse, signs) in
                [(FOp::Add, false, (false, false)), (FOp::Sub, false, (false, true)), (FOp::Sub, true, (true, false))]
            {
                let mut f = Func::new("product".into(), 0);
                if fast {
                    f.hints = RelaxHints::SIMD_FAST;
                }
                let [a, b, c, t, d] = std::array::from_fn(|_| f.vreg(cls));
                f.params = vec![a, b, c];
                f.rets = vec![cls];
                f.block();
                let block = &mut f.blocks[0];
                let bin = |op, d, x, y| {
                    if vector {
                        let v = match op {
                            FOp::Mul => VX::FMul(VW::D, NanBits::Host),
                            FOp::Add => VX::FAdd(VW::D, NanBits::Host),
                            _ => VX::FSub(VW::D, NanBits::Host),
                        };
                        Inst::VX(v, d, x, y)
                    } else {
                        Inst::FBin(op, true, d, x, y)
                    }
                };
                block.insts.push(bin(FOp::Mul, t, a, b));
                if clobber {
                    block.insts.push(Inst::Mov(a, c));
                }
                let (x, y) = if reverse { (c, t) } else { (t, c) };
                block.insts.push(bin(op, d, x, y));
                block.pos.resize(block.insts.len(), 0);
                block.term = Term::Ret(vec![d]);
                vectorize_reductions(&opts, &mut f);
                f.verify().unwrap();
                let got = f.blocks[0].insts.iter().find_map(|i| match i {
                    Inst::VFma(np, na, false, true, _, _, _, _) if vector => Some((*np, *na)),
                    Inst::FMulAdd(np, na, true, _, _, _, _) if !vector => Some((*np, *na)),
                    _ => None,
                });
                if expect {
                    assert!(
                        !f.blocks[0]
                            .insts
                            .iter()
                            .any(|i| matches!(i, Inst::FBin(FOp::Mul, ..) | Inst::VX(VX::FMul(..), ..))),
                        "redundant multiply"
                    );
                }
                assert_eq!(got, expect.then_some(signs), "{target} {fast} {fma} {avx} {clobber} {vector}");
            }
        }
    }
}

#[test]
fn folds_require_hint_and_reciprocals_normal_at_operand_width() {
    for double in [false, true] {
        let cls = if double { Cls::F64 } else { Cls::F32 };
        let bits = |n: f64| if double { n.to_bits() } else { (n as f32).to_bits() as u64 };
        let largest = if double { f64::MAX } else { f32::MAX as f64 };
        for fast in [false, true] {
            let mut f = Func::new("folds".into(), 0);
            if fast {
                f.hints = RelaxHints::SIMD_FAST;
            }
            let x = f.vreg(cls);
            f.params.push(x);
            f.block();
            let mut ret = Vec::new();
            for c in [-3.0, 0.0, f64::INFINITY, f64::NAN, largest] {
                let k = f.vreg(cls);
                let d = f.vreg(cls);
                f.blocks[0].insts.extend([Inst::Fconst(k, bits(c), double), Inst::FBin(FOp::Div, double, d, x, k)]);
                ret.push(d);
            }
            let zero = f.vreg(cls);
            let one = f.vreg(cls);
            f.blocks[0].insts.extend([Inst::Fconst(zero, 0, double), Inst::Fconst(one, bits(1.0), double)]);
            for (op, l, r) in
                [(FOp::Add, zero, x), (FOp::Sub, x, zero), (FOp::Sub, x, x), (FOp::Mul, x, zero), (FOp::Mul, one, x)]
            {
                let d = f.vreg(cls);
                f.blocks[0].insts.push(Inst::FBin(op, double, d, l, r));
                ret.push(d);
            }
            f.rets = vec![cls; ret.len()];
            let b = &mut f.blocks[0];
            b.pos.resize(b.insts.len(), 0);
            b.term = Term::Ret(ret.clone());
            vectorize_reductions(&Options::default(), &mut f);
            f.verify().unwrap();
            let mut ops = f.blocks[0].insts.iter().filter_map(|i| if let Inst::FBin(op, ..) = i { Some(*op) } else { None });
            assert_eq!(ops.next(), Some(if fast { FOp::Mul } else { FOp::Div }));
            assert_eq!(ops.filter(|op| *op == FOp::Div).count(), 4);
            for (j, &d) in ret[5..].iter().enumerate() {
                assert!(f.blocks[0].insts.iter().any(|i| match i {
                    Inst::FBin(_, _, to, ..) => !fast && d == *to,
                    Inst::Mov(to, from) => fast && d == *to && x == *from && matches!(j, 0 | 1 | 4),
                    Inst::Fconst(to, 0, _) => fast && d == *to && matches!(j, 2 | 3),
                    _ => false,
                }));
            }
        }
    }
}

/// Two independent reductions over the same input, or a prefix sum feeding
/// the second reduction. Only the first shape may run lanes in parallel.
#[test]
fn reduction_requires_independence_and_keeps_the_unfused_simd_fallback() {
    for double in [false, true] {
        let float = if double { Cls::F64 } else { Cls::F32 };
        for (fast, dependent, fma) in [(true, false, true), (true, false, false), (true, true, true), (false, false, true)] {
            let mut opts = Options::default();
            opts.target = "x86_64-unknown-linux-gnu".into();
            opts.cpu.avx = true;
            opts.cpu.avx2 = true;
            opts.cpu.fma = fma;
            let mut f = Func::new("sums".into(), 0);
            if fast {
                f.hints = RelaxHints::SIMD_FAST;
            }
            let [base, n, i, off, addr, enter, more] = std::array::from_fn(|_| f.vreg(Cls::I));
            let [sum, energy, x, square] = std::array::from_fn(|_| f.vreg(float));
            f.params = vec![base, n, sum, energy];
            f.rets = vec![float, float];
            for _ in 0..3 {
                f.block();
            }
            f.blocks[0].insts = vec![Inst::Iconst(i, 0), Inst::ICmp(Cond::Lt, false, enter, i, n)];
            f.blocks[0].term = Term::Branch(enter, 1, 2);
            let factor = if dependent { sum } else { x };
            f.blocks[1].insts = vec![
                Inst::IBinI(IOp::Shl, U64, off, i, if double { 3 } else { 2 }),
                Inst::IBin(IOp::Add, U64, addr, base, off),
                Inst::Load(if double { Mem::F64 } else { Mem::F32 }, x, addr, 0),
                Inst::FBin(FOp::Add, double, sum, sum, x),
                Inst::FBin(FOp::Mul, double, square, factor, x),
                Inst::FBin(FOp::Add, double, energy, energy, square),
                Inst::IBinI(IOp::Add, U64, i, i, 1),
                Inst::ICmp(Cond::Lt, false, more, i, n),
            ];
            f.blocks[1].term = Term::Branch(more, 1, 2);
            f.blocks[2].term = Term::Ret(vec![sum, energy]);
            for b in &mut f.blocks {
                b.pos.resize(b.insts.len(), 0);
            }
            if fast && !dependent {
                let mut single = f.clone();
                single.blocks[1].insts.remove(3); // keep only the sum of squares
                single.blocks[1].pos.pop();
                vectorize_reductions(&opts, &mut single);
                single.verify().unwrap();
                let updates = |b: &Block| {
                    b.insts.iter().filter_map(|i| match i {
                        Inst::VFma(_, _, _, _, acc, _, _, old) if acc == old => Some(*acc),
                        Inst::VX(VX::FAdd(_, _), acc, old, _) if acc == old => Some(*acc),
                        _ => None,
                    }).collect::<std::collections::HashSet<_>>().len()
                };
                assert!(single.blocks.iter().enumerate().any(|(j, b)| {
                    b.term.succs().any(|t| t == j as u32) && updates(b) == 4
                }), "single reduction needs four independent accumulators");
            }
            vectorize_reductions(&opts, &mut f);
            f.verify().unwrap();
            let any = |test: fn(&Inst) -> bool| f.blocks.iter().flat_map(|b| &b.insts).any(test);
            let wide = fast && !dependent;
            assert_eq!(any(|i| matches!(i, Inst::VFma(..))), wide && fma);
            assert_eq!(any(|i| matches!(i, Inst::VX(VX::FMul(..), ..))), wide && !fma);
            assert_eq!(any(|i| matches!(i, Inst::VLoad(..))), wide);
        }
    }
}

#[test]
fn minmax_select_uses_the_values_compared_at_the_branch() {
    for fast in [false, true] {
        for reverse in [false, true] {
            for clobber in [false, true] {
                let mut f = Func::new("select".into(), 0);
                if fast {
                    f.hints = RelaxHints::SIMD_FAST;
                }
                let [a, b, replacement, d] = std::array::from_fn(|_| f.vreg(Cls::F64));
                let cond = f.vreg(Cls::I);
                f.params = vec![a, b, replacement];
                f.rets = vec![Cls::F64];
                f.block();
                let block = &mut f.blocks[0];
                block.insts.push(Inst::FCmp(Cond::Lt, true, cond, a, b));
                if clobber {
                    block.insts.push(Inst::Mov(a, replacement));
                }
                let (t, e) = if reverse { (b, a) } else { (a, b) };
                block.insts.push(Inst::Sel(d, cond, t, e));
                block.pos.resize(block.insts.len(), 0);
                block.term = Term::Ret(vec![d]);
                vectorize_reductions(&Options::default(), &mut f);
                f.verify().unwrap();
                let op = if reverse { FOp::MaxGt } else { FOp::MinLt };
                assert_eq!(f.blocks[0].insts.contains(&Inst::FBin(op, true, d, t, e)), fast && !clobber);
            }
        }
    }
}
