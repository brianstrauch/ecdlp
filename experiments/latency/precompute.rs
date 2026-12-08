use crate::{
    gpu::{Config, CycleState, Gpu},
    math::*,
    prepared::Window,
    search::Search,
    setup,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::Path,
    time::Instant,
};

#[derive(Serialize, Deserialize)]
pub struct Precomputed {
    version: u32,
    p: u128,
    n: u128,
    g: Point,
    pub dp_bits: u32,
    pub jumps: Vec<Walk>,
    pub points: Vec<Walk>,
    pub operations: u64,
    pub build_seconds: f64,
}
fn known(mut w: Walk) -> Walk {
    w.a = add(w.a.value(), w.b.value(), N).into();
    w.b = 0.into();
    w
}
impl Precomputed {
    pub fn build(
        gpu: &Gpu,
        g: &Window,
        count: usize,
        dp: u32,
        goal: usize,
        seconds: f64,
    ) -> Result<Self, String> {
        if !(1..=28).contains(&dp) || goal == 0 || goal > 4_000_000 {
            return Err("Invalid precomputation size/density".into());
        }
        let mut s = setup::search(G, count, dp, 0x505245, g);
        for w in &mut s.table {
            *w = known(*w);
        }
        for w in &mut s.walks {
            *w = known(*w);
        }
        let states = gpu.buffer(&s.walks);
        let jumps = gpu.buffer(&s.table);
        let mut cycles = vec![CycleState::default(); count];
        let cycle_buffer = gpu.buffer(&cycles);
        let config = Config {
            order: N.into(),
            rounds: 256,
            dp_bits: dp,
            walk_count: count as u32,
            max_age: (24u64 << dp).min(u32::MAX as u64) as u32,
        };
        let start = Instant::now();
        let mut report = 0.;
        while s.points.len() < goal && start.elapsed().as_secs_f64() < seconds {
            gpu.step(&states, &jumps, config, &cycle_buffer)?;
            s.walks = gpu.read(&states, count);
            cycles = gpu.read(&cycle_buffer, count);
            for (i, w) in s.walks.iter_mut().enumerate() {
                s.operations += w.steps as u64;
                let mut restart = w.found == 2;
                if w.found == 1 {
                    let key = (w.x.value(), w.y.value());
                    if s.points.contains_key(&key) {
                        restart = true;
                    } else if s.points.len() < goal {
                        s.points.insert(key, *w);
                    }
                }
                if restart {
                    let scalar = s.rng.scalar(N);
                    *w = canonical_walk(Walk::new(g.point(scalar), scalar, 0), N);
                    cycles[i] = CycleState::default();
                }
            }
            gpu.write(&states, &s.walks);
            gpu.write(&cycle_buffer, &cycles);
            let elapsed = start.elapsed().as_secs_f64();
            if elapsed - report >= 10. {
                eprintln!(
                    "Precompute: {} endpoints, {} operations, {:.1}s",
                    s.points.len(),
                    s.operations,
                    elapsed
                );
                report = elapsed;
            }
        }
        Ok(Self {
            version: 1,
            p: P,
            n: N,
            g: G,
            dp_bits: dp,
            jumps: s.table,
            points: s.points.into_values().collect(),
            operations: s.operations,
            build_seconds: start.elapsed().as_secs_f64(),
        })
    }
    pub fn attach(&self, s: &mut Search) -> Result<(), String> {
        if self.version != 1 || self.p != P || self.n != N || self.g != G || self.jumps.len() != 128
        {
            return Err("Precomputation curve/format mismatch".into());
        }
        s.table = self.jumps.clone();
        s.dp_bits = self.dp_bits;
        s.points = self
            .points
            .iter()
            .map(|&w| ((w.x.value(), w.y.value()), w))
            .collect();
        Ok(())
    }
    pub fn verify(&self) -> Result<(), String> {
        if self.p != P || self.n != N || self.g != G || self.jumps.len() != 128 {
            return Err("Wrong precomputation curve".into());
        }
        // Independently check every jump and a deterministic sample of endpoints.
        for w in self
            .jumps
            .iter()
            .chain(self.points.iter().step_by((self.points.len() / 64).max(1)))
        {
            if w.b.value() != 0 || G.times(w.a.value()) != w.point() {
                return Err("Invalid precomputed scalar equation".into());
            }
        }
        Ok(())
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut out = BufWriter::new(File::create(path).map_err(|e| e.to_string())?);
        bincode::serialize_into(&mut out, self).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let table: Self =
            bincode::deserialize_from(BufReader::new(File::open(path).map_err(|e| e.to_string())?))
                .map_err(|e| e.to_string())?;
        table.verify()?;
        Ok(table)
    }
}
