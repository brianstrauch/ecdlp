use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/params.rs"));
const HALF_BITS: u32 = BITS / 2;
const HALF_MASK: u128 = (1 << HALF_BITS) - 1;
const FIELD_MASK: u128 = (1 << BITS) - 1;
const FIELD_C: u128 = (1 << BITS) - P;
pub const STORAGE_BITS: u32 = if BITS == 96 { 24 } else { 20 };

// Split into 40- or 48-bit halves so every intermediate fits in u128.
pub fn mul(a: u128, b: u128) -> u128 {
    if BITS <= 64 {
        return (a * b) % P;
    }
    let cross = (a & HALF_MASK) * (b >> HALF_BITS) + (a >> HALF_BITS) * (b & HALF_MASK);
    let low = (a & HALF_MASK) * (b & HALF_MASK) + ((cross & HALF_MASK) << HALF_BITS);
    let high = (a >> HALF_BITS) * (b >> HALF_BITS) + (cross >> HALF_BITS) + (low >> BITS);
    let folded = (low & FIELD_MASK) + high * FIELD_C;
    let reduced = (folded & FIELD_MASK) + (folded >> BITS) * FIELD_C;
    if reduced >= P {
        reduced - P
    } else {
        reduced
    }
}
pub fn add(a: u128, b: u128, modulus: u128) -> u128 {
    (a + b) % modulus
}
pub fn sub(a: u128, b: u128, modulus: u128) -> u128 {
    (a + modulus - b) % modulus
}
pub fn pow(mut a: u128, mut exponent: u128) -> u128 {
    let mut result = 1;
    while exponent != 0 {
        if exponent & 1 != 0 {
            result = mul(result, a);
        }
        a = mul(a, a);
        exponent >>= 1;
    }
    result
}
pub fn scalar_mul(mut a: u128, mut b: u128, modulus: u128) -> u128 {
    let mut result = 0;
    while b != 0 {
        if b & 1 != 0 {
            result = add(result, a, modulus);
        }
        a = add(a, a, modulus);
        b >>= 1;
    }
    result
}
pub fn scalar_inv(mut a: u128, modulus: u128) -> Option<u128> {
    let (mut b, mut x, mut y) = (modulus, 1i128, 0i128);
    while b != 0 {
        let quotient = a / b;
        (a, b) = (b, a % b);
        (x, y) = (y, x - quotient as i128 * y);
    }
    if a != 1 {
        return None;
    }
    Some(x.rem_euclid(modulus as i128) as u128)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: u128,
    pub y: u128,
    pub infinity: bool,
}
impl Point {
    pub const ZERO: Self = Self {
        x: 0,
        y: 0,
        infinity: true,
    };
    pub fn valid(self, b: u128) -> bool {
        self.infinity
            || (self.x < P
                && self.y < P
                && mul(self.y, self.y)
                    == add(
                        sub(mul(mul(self.x, self.x), self.x), mul(3, self.x), P),
                        b,
                        P,
                    ))
    }
    pub fn plus(self, other: Self) -> Self {
        if self.infinity {
            return other;
        }
        if other.infinity {
            return self;
        }
        if self.x == other.x && add(self.y, other.y, P) == 0 {
            return Self::ZERO;
        }
        let (num, den) = if self == other {
            (
                sub(mul(3, mul(self.x, self.x)), 3, P),
                add(self.y, self.y, P),
            )
        } else {
            (sub(other.y, self.y, P), sub(other.x, self.x, P))
        };
        let slope = mul(num, pow(den, P - 2));
        let x = sub(sub(mul(slope, slope), self.x, P), other.x, P);
        Self {
            x,
            y: sub(mul(slope, sub(self.x, x, P)), self.y, P),
            infinity: false,
        }
    }
    pub fn times(self, mut scalar: u128) -> Self {
        let mut result = Self::ZERO;
        let mut base = self;
        while scalar != 0 {
            if scalar & 1 != 0 {
                result = result.plus(base);
            }
            base = base.plus(base);
            scalar >>= 1;
        }
        result
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
// Retain the legacy type/layout: four 20-bit limbs, or 24-bit limbs for 96 bits.
pub struct U80(pub [u32; 4]);
impl From<u128> for U80 {
    fn from(value: u128) -> Self {
        Self(std::array::from_fn(|i| {
            ((value >> (STORAGE_BITS as usize * i)) & ((1 << STORAGE_BITS) - 1)) as u32
        }))
    }
}
impl U80 {
    pub fn value(self) -> u128 {
        self.0
            .iter()
            .rev()
            .fold(0, |v, &limb| (v << STORAGE_BITS) | limb as u128)
    }
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize)]
pub struct Walk {
    pub x: U80,
    pub y: U80,
    pub a: U80,
    pub b: U80,
    pub infinity: u32,
    pub found: u32,
    pub age: u32,
    pub steps: u32,
}
impl Walk {
    pub fn point(self) -> Point {
        Point {
            x: self.x.value(),
            y: self.y.value(),
            infinity: self.infinity != 0,
        }
    }
    pub fn new(point: Point, a: u128, b: u128) -> Self {
        Self {
            x: point.x.into(),
            y: point.y.into(),
            a: a.into(),
            b: b.into(),
            infinity: point.infinity as u32,
            ..Default::default()
        }
    }
}
pub fn branch(x: u128) -> usize {
    let v = x as u32 ^ (x >> 32) as u32 ^ (x >> 64) as u32;
    (v.wrapping_mul(0x9e3779b9) >> 25) as usize
}
pub fn canonical_walk(mut walk: Walk, order: u128) -> Walk {
    if walk.infinity == 0 && walk.y.value() & 1 != 0 {
        walk.y = (P - walk.y.value()).into();
        walk.a = sub(0, walk.a.value(), order).into();
        walk.b = sub(0, walk.b.value(), order).into();
    }
    walk
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    pub fn scalar(&mut self, n: u128) -> u128 {
        (((self.next() as u128) << 64) | self.next() as u128) % n
    }
}
