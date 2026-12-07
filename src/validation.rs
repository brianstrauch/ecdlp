use crate::{
    gpu::{Arithmetic, Config, CycleState, Gpu},
    math::*,
    search::Search,
};
use num_bigint::BigUint;
use std::sync::atomic::AtomicBool;

fn big(value: u128) -> BigUint {
    BigUint::from(value)
}
fn integer(value: BigUint) -> u128 {
    let digits = value.to_u64_digits();
    digits.first().copied().unwrap_or(0) as u128
        | ((digits.get(1).copied().unwrap_or(0) as u128) << 64)
}
pub fn run(gpu: &Gpu) -> Result<(), String> {
    let mut rng = Rng(1234);
    let edges = [
        0,
        1,
        2,
        64,
        65,
        (1 << 20) - 1,
        1 << 20,
        (1 << 40) - 1,
        1 << 40,
        (1 << 60) - 1,
        1 << 60,
        (1 << 26) - 1,
        1 << 26,
        (1 << 27) - 1,
        1 << 27,
        (1 << 54) - 1,
        1 << 54,
        P - 65,
        P - 2,
        P - 1,
    ];
    let mut samples = Vec::new();
    for a in edges.into_iter().filter(|&a| a < P) {
        for b in edges.into_iter().filter(|&b| b < P) {
            samples.push(Arithmetic {
                a: a.into(),
                b: b.into(),
                ..Default::default()
            });
        }
    }
    // Cover every possible initial run of zero bits in binary inversion,
    // including runs spanning several limbs and their negative residues.
    for bit in 0..BITS {
        for b in [1u128 << bit, P - (1u128 << bit)] {
            for a in [1, P - 1] {
                samples.push(Arithmetic {
                    a: a.into(),
                    b: b.into(),
                    ..Default::default()
                });
            }
        }
    }
    // Exercise simultaneous carry boundaries in the 27+27+26-bit layout.
    let mut boundary_values = Vec::new();
    for low in [0, 1, (1u128 << 27) - 2, (1u128 << 27) - 1] {
        for middle in [0, 1, (1u128 << 27) - 2, (1u128 << 27) - 1] {
            for high in [0, 1, (1u128 << 26) - 2, (1u128 << 26) - 1] {
                let value = low + (middle << 27) + (high << 54);
                if value < P {
                    boundary_values.push(value);
                }
            }
        }
    }
    for &a in &boundary_values {
        for &b in &boundary_values {
            samples.push(Arithmetic {
                a: a.into(),
                b: b.into(),
                ..Default::default()
            });
        }
    }
    // Native 32-bit word boundaries, including simultaneous carries/borrows.
    let mut native_boundaries = Vec::new();
    let top_bits = if BITS == 96 { 32 } else { 16 };
    for low in [0, 1, (1u128 << 32) - 2, (1u128 << 32) - 1] {
        for middle in [0, 1, (1u128 << 32) - 2, (1u128 << 32) - 1] {
            for high in [0, 1, (1u128 << top_bits) - 2, (1u128 << top_bits) - 1] {
                let value = low + (middle << 32) + (high << 64);
                if value < P {
                    native_boundaries.push(value);
                }
            }
        }
    }
    for &a in &native_boundaries {
        for &b in &native_boundaries {
            samples.push(Arithmetic {
                a: a.into(),
                b: b.into(),
                ..Default::default()
            });
        }
    }
    for _ in 0..8192 {
        samples.push(Arithmetic {
            a: rng.scalar(P).into(),
            b: rng.scalar(P).into(),
            ..Default::default()
        });
    }
    gpu.arithmetic(&mut samples)?;
    let p = big(P);
    for item in &samples {
        let a = item.a.value();
        let b = item.b.value();
        let expected = integer((big(a) * big(b)) % &p);
        assert_eq!(mul(a, b), expected, "CPU multiplication");
        assert_eq!(
            item.product.value(),
            expected,
            "Metal multiplication {a:x} * {b:x}"
        );
        assert_eq!(item.sum.value(), (a + b) % P, "Metal addition");
        assert_eq!(
            item.scalar_sum.value(),
            (a + b) % P,
            "Metal scalar addition"
        );
        assert_eq!(
            item.difference.value(),
            (a + P - b) % P,
            "Metal subtraction"
        );
        let inverse = big(b).modpow(&big(P - 2), &p);
        assert_eq!(
            item.double_difference.value(),
            (a + 2 * P - 2 * b) % P,
            "Metal double subtraction"
        );
        assert_eq!(
            item.quotient.value(),
            integer(big(a) * inverse % &p),
            "Metal inverse"
        );
    }
    println!(
        "PASS: {} GPU arithmetic cases against independent BigUint calculations",
        samples.len()
    );
    assert!(G.valid(CURVE_B));
    assert!(G.times(N).infinity);
    for _ in 0..1000 {
        let a = rng.scalar(N);
        let b = rng.scalar(N);
        assert_eq!(scalar_mul(a, b, N), integer(big(a) * big(b) % big(N)));
        if a != 0 {
            assert_eq!(scalar_mul(a, scalar_inv(a, N).unwrap(), N), 1);
        }
    }
    let secret = if BITS == 96 { 0x7f82a611aacc994912341234 } else { 0x7f82a611aacc99491234 } % N;
    let target = G.times(secret);
    let mut search = Search::new("test".into(), target, G, N, CURVE_B, 256, 24, 99);
    check_walks(gpu, &mut search)?;

    check_cycles(gpu, target)?;
    if BITS == 96 {
        check_long_search_limits(gpu)?;
    }

    let a = rng.scalar(N);
    let b = rng.scalar(N);
    let old = Walk::new(G.times(a).plus(target.times(b)), a, b);
    let new = Walk::new(old.point(), sub(a, secret, N), add(b, 1, N));
    assert_eq!(search.collision(old, new), Some(secret));
    println!("PASS: full-width scalar recovery from a known collision");

    let (generator, order) = if BITS >= 80 { small_subgroup() } else { (G, N) };
    let secret = 1789213 % order;
    let target = generator.times(secret);
    let mut toy = Search::new(
        format!("{BITS}-bit-field subgroup test"),
        target,
        generator,
        order,
        if BITS >= 80 { 0 } else { CURVE_B },
        if BITS >= 80 { 256 } else { WALKERS },
        if BITS >= 80 { 4 } else { DP_BITS },
        13,
    );
    let result = toy.run(gpu, 120.0, 256, None, 1_000_000, &AtomicBool::new(false))?;
    assert_eq!(result, Some(secret), "End-to-end search");
    // Save and load a real state, including its collision table.
    let file = std::env::temp_dir().join(format!(
        "ecdlp{BITS}-validation-{}.checkpoint",
        std::process::id()
    ));
    toy.save(&file)?;
    let mut restored = Search::load(&file)?;
    assert_eq!(restored.version, toy.version);
    assert_eq!(restored.table.len(), toy.table.len());
    assert_eq!(restored.operations, toy.operations);
    assert_eq!(restored.points.len(), toy.points.len());
    // Restarting a saved negation window must retain the scalar invariant and
    // still reach a useful collision, even though window metadata is transient.
    let result = restored.run(gpu, 120.0, 256, None, 1_000_000, &AtomicBool::new(false))?;
    assert_eq!(result, Some(secret), "Resumed end-to-end search");
    std::fs::remove_file(file).map_err(|e| e.to_string())?;
    println!("PASS: complete known-secret search and checkpoint round-trip");
    Ok(())
}

fn check_long_search_limits(gpu: &Gpu) -> Result<(), String> {
    // All these x coordinates look distinguished if only the low 24 bits
    // are checked. Verify the full 28-bit predicate and the u32 age ceiling.
    for low in [1u128 << 24, 1 << 27, 1 << 28] {
        let point = (0..1000u128).find_map(|high| {
            let x = low + (high << 32);
            let rhs = add(sub(mul(mul(x, x), x), mul(3, x), P), CURVE_B, P);
            let y = pow(rhs, (P + 1) / 4);
            let point = Point { x, y, infinity: false };
            point.valid(CURVE_B).then_some(point)
        }).expect("test point");
        let table = gpu.buffer(&vec![Walk::new(point, 0, 0); 128]);
        for age in [0, u32::MAX - 1] {
            let mut walk = Walk::new(Point::ZERO, 0, 0);
            walk.age = age;
            let states = gpu.buffer(&[walk]);
            let cycles = gpu.buffer(&[CycleState::default()]);
            let cfg = Config {
                order: N.into(), rounds: 1, dp_bits: 28,
                walk_count: 1, max_age: u32::MAX,
            };
            gpu.step(&states, &table, cfg, &cycles)?;
            let actual = gpu.read::<Walk>(&states, 1)[0];
            let distinguished = point.x & ((1 << 28) - 1) == 0;
            assert_eq!(actual.found, if distinguished { 1 } else if age == 0 { 0 } else { 2 });
            assert_eq!(actual.age, if distinguished { 0 } else { age + 1 });
            assert_eq!(actual.steps, 1);
        }
    }
    println!("PASS: 28-bit distinguished points and saturated age limits");
    Ok(())
}

pub(crate) fn small_subgroup() -> (Point, u128) {
    // Over these fields, y^2=x^3-3x has p+1 points (p=3 mod 4).
    // A small prime subgroup makes an actual full search practical in a test.
    let order = if BITS == 96 { 178481u128 } else { 616318177u128 };
    assert_eq!((P + 1) % order, 0);
    let mut generator = Point::ZERO;
    for x in 1..100u128 {
        let rhs = sub(mul(mul(x, x), x), mul(3, x), P);
        let y = pow(rhs, (P + 1) / 4);
        if mul(y, y) == rhs {
            let candidate = Point {
                x,
                y,
                infinity: false,
            }
            .times((P + 1) / order);
            if !candidate.infinity {
                generator = candidate;
                break;
            }
        }
    }
    assert!(!generator.infinity && generator.times(order).infinity);
    (generator, order)
}

// Independent CPU point arithmetic and an explicit scalar cycle-state machine.
pub(crate) fn reference_dispatch(
    walk: &mut Walk,
    cycle: &mut CycleState,
    table: &[Walk],
    cfg: Config,
) {
    walk.found = 0;
    walk.steps = 0;
    cycle.escapes = 0;
    if cycle.valid == 0 && walk.infinity == 0 {
        cycle.minimum = walk.x;
        cycle.valid = 1;
        cycle.count = 0;
        cycle.double_next = 0;
    }
    let order = cfg.order.value();
    for _ in 0..cfg.rounds {
        if walk.found != 0 {
            break;
        }
        let escaped = cycle.double_next != 0;
        let step = if escaped {
            *walk
        } else {
            table[branch(walk.x.value())]
        };
        let point = walk.point().plus(step.point());
        let age = walk.age;
        let steps = walk.steps;
        *walk = Walk::new(
            point,
            add(walk.a.value(), step.a.value(), order),
            add(walk.b.value(), step.b.value(), order),
        );
        walk.age = age + 1;
        walk.steps = steps + 1;

        *walk = canonical_walk(*walk, order);
        cycle.escapes += u32::from(escaped);
        if walk.infinity != 0 {
            cycle.valid = 0;
            cycle.double_next = 0;
        } else if escaped || cycle.valid == 0 {
            cycle.minimum = walk.x;
            cycle.valid = 1;
            cycle.count = 0;
            cycle.double_next = 0;
        } else if walk.x == cycle.minimum {
            cycle.double_next = 1;
        } else if walk.x.value() < cycle.minimum.value() {
            cycle.minimum = walk.x;
            cycle.count = 0;
        } else {
            cycle.count = (cycle.count + 1) % 16;
            if cycle.count == 0 {
                cycle.minimum = walk.x;
            }
        }

        if walk.infinity == 0 && walk.x.value() & ((1 << cfg.dp_bits) - 1) == 0 {
            walk.found = 1;
            walk.age = 0;
        } else if walk.age >= cfg.max_age {
            walk.found = 2;
        }
    }
}
fn compare_dispatches(
    gpu: &Gpu,
    search: &Search,
    rounds: &[u32],
) -> Result<Vec<CycleState>, String> {
    let mut expected = search.walks.clone();
    let mut expected_cycles = vec![CycleState::default(); expected.len()];
    let states = gpu.buffer(&expected);
    let table = gpu.buffer(&search.table);
    let cycles = gpu.buffer(&expected_cycles);
    let mut total_escapes = vec![0; expected.len()];
    let mut last_cycles = expected_cycles.clone();
    for &rounds in rounds {
        let cfg = Config {
            order: search.order.into(),
            rounds,
            dp_bits: 24,
            walk_count: expected.len() as u32,
            max_age: 24 * (1 << 24),
        };
        gpu.step(&states, &table, cfg, &cycles)?;
        let actual: Vec<Walk> = gpu.read(&states, expected.len());
        last_cycles = gpu.read(&cycles, expected.len());
        for i in 0..expected.len() {
            reference_dispatch(
                &mut expected[i],
                &mut expected_cycles[i],
                &search.table,
                cfg,
            );
            let a = actual[i];
            let e = expected[i];
            assert_eq!(a.point(), e.point(), "GPU point step, walker {i}");
            assert_eq!(
                (a.steps, a.age, a.found),
                (e.steps, e.age, e.found),
                "GPU counters"
            );
            assert_eq!((a.a, a.b), (e.a, e.b), "GPU coefficients");
            assert_eq!(
                a.point(),
                search
                    .generator
                    .times(a.a.value())
                    .plus(search.target.times(a.b.value())),
                "Walk coefficient invariant"
            );

            assert!(a.infinity != 0 || a.y.value() & 1 == 0);
            assert_eq!(
                last_cycles[i], expected_cycles[i],
                "GPU cycle metadata, walker {i}"
            );
            total_escapes[i] += last_cycles[i].escapes;
        }
    }
    for (cycle, total) in last_cycles.iter_mut().zip(total_escapes) {
        cycle.escapes = total;
    }
    Ok(last_cycles)
}
fn check_walks(gpu: &Gpu, search: &mut Search) -> Result<(), String> {
    search.walks[0] = Walk::new(Point::ZERO, 0, 0);
    let index = branch(G.x);
    search.table[index] = Walk::new(G, 1, 0);
    search.walks[1] = Walk::new(G, 1, 0);
    search.walks[2] = Walk::new(
        Point {
            x: G.x,
            y: P - G.y,
            infinity: false,
        },
        N - 1,
        0,
    );
    compare_dispatches(gpu, search, &[1, 3, 17, 256])?;
    println!(
        "PASS: CPU/GPU walks, coefficient invariants, exceptional points and dispatch continuity"
    );
    Ok(())
}
fn check_cycles(gpu: &Gpu, target: Point) -> Result<(), String> {
    // Build exact cycles of each relevant length, with a distinct branch per
    // point. Start a walker at every phase to verify escape at the same minimum.
    for length in [1, 2, 4, 6, 8, 10, 12, 14, 16] {
        let mut search = Search::new(
            "constructed cycle".into(),
            target,
            G,
            N,
            CURVE_B,
            32,
            24,
            717,
        );
        let mut nodes = Vec::<Walk>::new();
        let mut occupied = [false; 128];
        for scalar in 1..10000 {
            let node = canonical_walk(Walk::new(G.times(scalar), scalar, 0), N);
            let index = branch(node.x.value());
            if !occupied[index] && node.x.value() & ((1 << 24) - 1) != 0 {
                nodes.push(node);
                occupied[index] = true;
                if nodes.len() == length {
                    break;
                }
            }
        }
        assert_eq!(nodes.len(), length);
        for i in 0..length {
            let from = nodes[i];
            let to = nodes[(i + 1) % length];
            // Use -to - from so each edge also exercises scalar negation.
            let scalar = sub(sub(0, to.a.value(), N), from.a.value(), N);
            search.table[branch(from.x.value())] = Walk::new(G.times(scalar), scalar, 0);
        }
        for (i, walk) in search.walks.iter_mut().enumerate() {
            *walk = nodes[i % length];
        }
        let minimum = *nodes.iter().min_by_key(|w| w.x.value()).unwrap();
        let expected_exit = canonical_walk(
            Walk::new(
                minimum.point().plus(minimum.point()),
                add(minimum.a.value(), minimum.a.value(), N),
                0,
            ),
            N,
        )
        .point();
        let cfg = Config {
            order: N.into(),
            rounds: 1,
            dp_bits: 24,
            walk_count: 32,
            max_age: 24 * (1 << 24),
        };
        for &node in &nodes {
            let mut walk = node;
            let mut cycle = CycleState::default();
            for _ in 0..=2 * length {
                reference_dispatch(&mut walk, &mut cycle, &search.table, cfg);
                if cycle.escapes != 0 {
                    break;
                }
            }
            assert_eq!(cycle.escapes, 1, "Cycle escape must occur within two laps");
            assert_eq!(
                walk.point(),
                expected_exit,
                "Every phase must escape by doubling the same minimum"
            );
        }
        let cycles = compare_dispatches(gpu, &search, &[1, 3, 5, 8, 17])?;
        assert!(
            cycles.iter().all(|c| c.escapes > 0),
            "A {length}-cycle failed to escape"
        );
    }
    // Opposite representations must fold into identical coordinates while both
    // keep the coefficient relation. Zero coefficients must remain zero.
    let a = Walk::new(G, 1, 0);
    let b = Walk::new(
        Point {
            x: G.x,
            y: P - G.y,
            infinity: false,
        },
        N - 1,
        0,
    );
    assert_eq!(canonical_walk(a, N).a, canonical_walk(b, N).a);
    assert_eq!(canonical_walk(b, N).b.value(), 0);
    println!("PASS: manufactured cycles of lengths 1,2,4,6,8,10,12,14,16 escape from every phase");
    Ok(())
}
