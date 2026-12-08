//! Fixed-position windows and batch normalization for target-dependent setup.
//! The existing affine arithmetic remains the independent verification path.
use crate::math::*;

#[derive(Clone, Copy)]
pub struct Projective {
    pub x: u128,
    pub y: u128,
    pub z: u128,
}
impl Projective {
    pub const ZERO: Self = Self { x: 0, y: 1, z: 0 };
    pub fn from_point(p: Point) -> Self {
        if p.infinity {
            Self::ZERO
        } else {
            Self {
                x: p.x,
                y: p.y,
                z: 1,
            }
        }
    }
    pub fn double(self) -> Self {
        if self.z == 0 || self.y == 0 {
            return Self::ZERO;
        }
        let delta = mul(self.z, self.z);
        let gamma = mul(self.y, self.y);
        let beta = mul(self.x, gamma);
        let alpha = mul(3, mul(sub(self.x, delta, P), add(self.x, delta, P)));
        let x = sub(mul(alpha, alpha), mul(8, beta), P);
        let y = sub(
            mul(alpha, sub(mul(4, beta), x, P)),
            mul(8, mul(gamma, gamma)),
            P,
        );
        let z = mul(2, mul(self.y, self.z));
        Self { x, y, z }
    }
    pub fn plus(self, q: Point) -> Self {
        if q.infinity {
            return self;
        }
        if self.z == 0 {
            return Self::from_point(q);
        }
        let zz = mul(self.z, self.z);
        let u = mul(q.x, zz);
        let s = mul(q.y, mul(self.z, zz));
        let h = sub(u, self.x, P);
        let r = mul(2, sub(s, self.y, P));
        if h == 0 {
            return if r == 0 { self.double() } else { Self::ZERO };
        }
        let hh = mul(h, h);
        let i = mul(4, hh);
        let j = mul(h, i);
        let v = mul(self.x, i);
        let x = sub(sub(mul(r, r), j, P), mul(2, v), P);
        let y = sub(mul(r, sub(v, x, P)), mul(2, mul(self.y, j)), P);
        let z = mul(2, mul(self.z, h));
        Self { x, y, z }
    }
    pub fn affine(self) -> Point {
        normalize(&[self])[0]
    }
}

pub fn normalize(points: &[Projective]) -> Vec<Point> {
    let mut product = 1;
    let mut prefixes = Vec::with_capacity(points.len());
    for p in points {
        prefixes.push(product);
        if p.z != 0 {
            product = mul(product, p.z);
        }
    }
    let mut reciprocal = pow(product, P - 2);
    let mut out = vec![Point::ZERO; points.len()];
    for i in (0..points.len()).rev() {
        let p = points[i];
        if p.z == 0 {
            continue;
        }
        let inverse = mul(reciprocal, prefixes[i]);
        reciprocal = mul(reciprocal, p.z);
        let squared = mul(inverse, inverse);
        out[i] = Point {
            x: mul(p.x, squared),
            y: mul(p.y, mul(squared, inverse)),
            infinity: false,
        };
    }
    out
}

pub struct Window {
    rows: Vec<[Point; 16]>,
}
impl Window {
    pub fn new(mut base: Point) -> Self {
        let mut rows = Vec::new();
        for _ in 0..BITS.div_ceil(4) {
            let mut points = Vec::with_capacity(16);
            let mut q = Projective::ZERO;
            for _ in 0..16 {
                points.push(q);
                q = q.plus(base);
            }
            let affine = normalize(&points);
            let mut row = [Point::ZERO; 16];
            row.copy_from_slice(&affine);
            rows.push(row);
            base = Projective::from_point(base)
                .double()
                .double()
                .double()
                .double()
                .affine();
        }
        Self { rows }
    }
    pub fn accumulate(&self, mut q: Projective, mut scalar: u128) -> Projective {
        for row in &self.rows {
            q = q.plus(row[(scalar & 15) as usize]);
            scalar >>= 4;
        }
        q
    }
    pub fn point(&self, scalar: u128) -> Point {
        self.accumulate(Projective::ZERO, scalar).affine()
    }
    pub fn pairs(&self, other: &Self, pairs: &[(u128, u128)]) -> Vec<Point> {
        let mut out = Vec::with_capacity(pairs.len());
        for chunk in pairs.chunks(4096) {
            let points: Vec<_> = chunk
                .iter()
                .map(|&(a, b)| other.accumulate(self.accumulate(Projective::ZERO, a), b))
                .collect();
            out.extend(normalize(&points));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projective_and_windows_match_independent_affine_arithmetic() {
        let q = G.times(1234567);
        let g = Window::new(G);
        let h = Window::new(q);
        let mut rng = Rng(111);
        let mut pairs = vec![
            (0, 0),
            (1, 0),
            (0, 1),
            (N - 1, 0),
            (0, N - 1),
            (N - 1234567, 1),
        ];
        for _ in 0..128 {
            pairs.push((rng.scalar(N), rng.scalar(N)));
        }
        let actual = g.pairs(&h, &pairs);
        for ((a, b), got) in pairs.into_iter().zip(actual) {
            assert_eq!(got, G.times(a).plus(q.times(b)));
        }
        assert_eq!(Projective::from_point(G).plus(G).affine(), G.plus(G));
        assert_eq!(
            Projective::from_point(G)
                .plus(Point {
                    x: G.x,
                    y: P - G.y,
                    infinity: false
                })
                .affine(),
            Point::ZERO
        );
    }
}
