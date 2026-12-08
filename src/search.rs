use crate::{
    gpu::{Config, CycleState, Gpu},
    math::*,
};

#[derive(Default, Debug)]
pub struct Diagnostics {
    pub cycle_escapes: u64,
    pub age_restarts: u64,
    pub fruitless: u64,
    pub distinguished_hits: u64,
}
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

#[derive(Serialize, Deserialize)]
pub struct Search {
    pub version: u32,
    pub label: String,
    pub target: Point,
    pub generator: Point,
    pub order: u128,
    pub curve_b: u128,
    pub walks: Vec<Walk>,
    pub table: Vec<Walk>,
    pub points: HashMap<(u128, u128), Walk>,
    pub rng: Rng,
    pub dp_bits: u32,
    pub operations: u64,
    pub elapsed: f64,
    #[serde(skip)]
    pub diagnostics: Diagnostics,
}
impl Search {
    fn empty(
        label: String,
        target: Point,
        generator: Point,
        order: u128,
        curve_b: u128,
        count: usize,
        dp_bits: u32,
        seed: u64,
    ) -> Self {
        Self {
            version: 2,
            label,
            target,
            generator,
            order,
            curve_b,
            walks: Vec::with_capacity(count),
            table: Vec::with_capacity(128),
            points: HashMap::new(),
            rng: Rng(seed),
            dp_bits,
            operations: 0,
            elapsed: 0.0,
            diagnostics: Diagnostics::default(),
        }
    }
    pub fn new(
        label: String,
        target: Point,
        generator: Point,
        order: u128,
        curve_b: u128,
        count: usize,
        dp_bits: u32,
        seed: u64,
    ) -> Self {
        let mut search = Self::empty(
            label, target, generator, order, curve_b, count, dp_bits, seed,
        );
        for _ in 0..128 {
            let step = search.fresh_unfolded();
            search.table.push(step);
        }
        for _ in 0..count {
            let walk = search.fresh();
            search.walks.push(walk);
        }
        search
    }
    pub fn new_prepared(
        label: String,
        target: Point,
        generator: Point,
        order: u128,
        curve_b: u128,
        count: usize,
        dp_bits: u32,
        seed: u64,
    ) -> Self {
        let mut search = Self::empty(
            label, target, generator, order, curve_b, count, dp_bits, seed,
        );
        let mut generated = search.fresh_batch(count + 128);
        search.walks = generated
            .split_off(128)
            .into_iter()
            .map(|w| canonical_walk(w, order))
            .collect();
        search.table = generated;
        search
    }
    fn fresh_batch(&mut self, count: usize) -> Vec<Walk> {
        use crate::prepared::Window;
        let generator = Window::new(self.generator);
        let target = Window::new(self.target);
        let mut pairs: Vec<_> = (0..count)
            .map(|_| (self.rng.scalar(self.order), self.rng.scalar(self.order)))
            .collect();
        let mut points = generator.pairs(&target, &pairs);
        for (pair, point) in pairs.iter_mut().zip(points.iter_mut()) {
            while point.infinity {
                *pair = (self.rng.scalar(self.order), self.rng.scalar(self.order));
                *point = generator.pairs(&target, &[*pair])[0];
            }
        }
        points
            .into_iter()
            .zip(pairs)
            .map(|(p, (a, b))| Walk::new(p, a, b))
            .collect()
    }
    pub(crate) fn fresh(&mut self) -> Walk {
        let walk = self.fresh_unfolded();
        canonical_walk(walk, self.order)
    }
    /// Add walkers without changing existing scalar equations or saved points.
    pub fn ensure_walkers(&mut self, count: usize) {
        if count > self.walks.len() {
            let generated = self.fresh_batch(count - self.walks.len());
            self.walks
                .extend(generated.into_iter().map(|w| canonical_walk(w, self.order)));
        }
    }
    // Addition-table entries retain both signs; walker states are canonical.
    fn fresh_unfolded(&mut self) -> Walk {
        loop {
            let a = self.rng.scalar(self.order);
            let b = self.rng.scalar(self.order);
            let point = self.generator.times(a).plus(self.target.times(b));
            if !point.infinity {
                return Walk::new(point, a, b);
            }
        }
    }
    pub fn collision(&self, old: Walk, new: Walk) -> Option<u128> {
        if old.point() != new.point() {
            return None;
        }
        let numerator = sub(old.a.value(), new.a.value(), self.order);
        let denominator = sub(new.b.value(), old.b.value(), self.order);
        let inverse = scalar_inv(denominator, self.order)?;
        let scalar = scalar_mul(numerator, inverse, self.order);
        (self.generator.times(scalar) == self.target).then_some(scalar)
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let temporary = path.with_extension("checkpoint.tmp");
        let file = fs::File::create(&temporary).map_err(|e| e.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        bincode::serialize_into(&mut writer, self).map_err(|e| e.to_string())?;
        use std::io::Write;
        writer.flush().map_err(|e| e.to_string())?;
        writer.get_ref().sync_all().map_err(|e| e.to_string())?;
        fs::rename(temporary, path).map_err(|e| e.to_string())
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        let search: Self =
            bincode::deserialize_from(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
        if search.version != 2
            || search.walks.is_empty()
            || search.walks.len() % 8 != 0
            || search.table.len() != 128
            || !(1..=28).contains(&search.dp_bits)
            || !search.target.valid(search.curve_b)
            || !search.generator.valid(search.curve_b)
        {
            return Err("Invalid checkpoint: expected negation format version 2".into());
        }
        Ok(search)
    }
    pub fn run(
        &mut self,
        gpu: &Gpu,
        seconds: f64,
        rounds: u32,
        checkpoint: Option<&Path>,
        max_points: usize,
        stop: &AtomicBool,
    ) -> Result<Option<u128>, String> {
        self.diagnostics = Diagnostics::default();
        let states = gpu.buffer(&self.walks);
        let table = gpu.buffer(&self.table);
        // Cycle windows may safely restart on resume; points and coefficients
        // retain their meaning. The window chooses the same minimum of a cycle.
        let mut cycle_states = vec![CycleState::default(); self.walks.len()];
        let cycles = gpu.buffer(&cycle_states);
        let config = Config {
            order: self.order.into(),
            rounds,
            dp_bits: self.dp_bits,
            walk_count: self.walks.len() as u32,
            max_age: (24u64 << self.dp_bits).min(u32::MAX as u64) as u32,
        };
        let start = Instant::now();
        let initial_ops = self.operations;
        let prior_elapsed = self.elapsed;
        let mut last_report = 0.0;
        let mut last_save = 0.0;
        let mut gpu_seconds = 0.0;
        while !stop.load(Ordering::Relaxed)
            && (seconds == 0.0 || start.elapsed().as_secs_f64() < seconds)
        {
            gpu_seconds += gpu.step(&states, &table, config, &cycles)?;
            self.walks = gpu.read(&states, self.walks.len());
            cycle_states = gpu.read(&cycles, self.walks.len());
            self.diagnostics.cycle_escapes +=
                cycle_states.iter().map(|s| s.escapes as u64).sum::<u64>();
            let mut cycle_dirty = false;
            for index in 0..self.walks.len() {
                let walk = self.walks[index];
                self.operations += walk.steps as u64;
            }
            self.elapsed = prior_elapsed + start.elapsed().as_secs_f64();
            for index in 0..self.walks.len() {
                let walk = self.walks[index];
                match walk.found {
                    1 => {
                        self.diagnostics.distinguished_hits += 1;
                        let key = (walk.x.value(), walk.y.value());
                        if let Some(&old) = self.points.get(&key) {
                            if let Some(scalar) = self.collision(old, walk) {
                                return Ok(Some(scalar));
                            }
                            self.walks[index] = self.fresh();
                            self.diagnostics.fruitless += 1;
                            cycle_states[index] = CycleState::default();
                            cycle_dirty = true;
                        } else {
                            self.points.insert(key, walk);
                        }
                    }
                    2 => {
                        self.walks[index] = self.fresh();
                        self.diagnostics.age_restarts += 1;
                        cycle_states[index] = CycleState::default();
                        cycle_dirty = true;
                    }
                    _ => {}
                }
            }
            gpu.write(&states, &self.walks);
            if cycle_dirty {
                gpu.write(&cycles, &cycle_states);
            }
            let elapsed = start.elapsed().as_secs_f64();
            self.elapsed = prior_elapsed + elapsed;
            if elapsed - last_report >= 10.0 {
                eprintln!(
                    "{:.1}s  {} steps  {:.2} M steps/s  {} distinguished points",
                    self.elapsed,
                    self.operations,
                    (self.operations - initial_ops) as f64 / elapsed / 1e6,
                    self.points.len()
                );
                last_report = elapsed;
            }
            if let Some(path) = checkpoint {
                if elapsed - last_save >= 60.0 {
                    self.save(path)?;
                    last_save = elapsed;
                }
            }
            if self.points.len() >= max_points {
                eprintln!("Distinguished-point memory limit reached; saving progress.");
                break;
            }
        }
        self.elapsed = prior_elapsed + start.elapsed().as_secs_f64();
        let segment_seconds = start.elapsed().as_secs_f64();
        eprintln!(
            "Run: {} steps in {:.3}s ({:.2} M steps/s)",
            self.operations - initial_ops,
            segment_seconds,
            (self.operations - initial_ops) as f64 / segment_seconds.max(1e-9) / 1e6
        );
        eprintln!(
            "GPU execution: {:.3}s of {:.3}s total",
            gpu_seconds, segment_seconds
        );
        eprintln!("Negation diagnostics: {:?}", self.diagnostics);
        if let Some(path) = checkpoint {
            self.save(path)?;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_initialization_preserves_seeded_search_state() {
        let target = G.times(1234567);
        for seed in [17, 99] {
            let reference = Search::new("setup".into(), target, G, N, CURVE_B, 32, DP_BITS, seed);
            let prepared =
                Search::new_prepared("setup".into(), target, G, N, CURVE_B, 32, DP_BITS, seed);
            assert_eq!(
                bincode::serialize(&reference).unwrap(),
                bincode::serialize(&prepared).unwrap()
            );
        }
    }

    #[test]
    fn expanding_a_checkpoint_preserves_its_existing_equations() {
        let target = G.times(1234567);
        let mut search = Search::new("migration".into(), target, G, N, CURVE_B, 8, 8, 99);
        let first = search.walks[0];
        search
            .points
            .insert((first.x.value(), first.y.value()), first);
        search.operations = 123456;
        search.elapsed = 7.5;
        let old_walks = bincode::serialize(&search.walks).unwrap();
        let old_table = bincode::serialize(&search.table).unwrap();
        search.ensure_walkers(32);
        assert_eq!(search.walks.len(), 32);
        assert_eq!(old_walks, bincode::serialize(&search.walks[..8]).unwrap());
        assert_eq!(old_table, bincode::serialize(&search.table).unwrap());
        assert_eq!(search.points.len(), 1);
        assert_eq!((search.operations, search.elapsed), (123456, 7.5));
        for walk in &search.walks {
            assert_eq!(
                walk.point(),
                G.times(walk.a.value()).plus(target.times(walk.b.value()))
            );
        }
        let serialized = bincode::serialize(&search).unwrap();
        let mut restored: Search = bincode::deserialize(&serialized).unwrap();
        restored.ensure_walkers(16);
        assert_eq!(serialized, bincode::serialize(&restored).unwrap());
    }
}
