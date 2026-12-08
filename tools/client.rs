use anyhow::{ensure, Context, Result};
use chrono::NaiveDate;
use hmac::{Hmac, Mac};
use num_bigint::BigUint;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{sync::LazyLock, time::Duration};

pub const API: &str = "https://ecdlp.live";
pub const HANDLE: &str = "brianstrauch";
pub const REPO: &str = "https://github.com/brianstrauch/ecdlp";
pub const METHOD: &str = "Apple Metal; negation rho; native fields; in-place inversion";
pub const BITS: [u32; 5] = [36, 52, 64, 80, 96];
pub type Point = (u128, u128);

pub fn string(value: &Value) -> Result<&str> {
    value.as_str().context("Expected a JSON string")
}
pub fn integer(value: &Value) -> Result<u64> {
    value.as_u64().context("Expected an unsigned JSON integer")
}
pub fn hex(value: &Value) -> Result<u128> {
    Ok(u128::from_str_radix(string(value)?, 16)?)
}
pub fn midnight(date: &str) -> Result<i64> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")?;
    ensure!(
        day.format("%Y-%m-%d").to_string() == date,
        "Invalid UTC date"
    );
    Ok(day.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp())
}
pub fn anchor(timestamp: i64) -> Result<u64> {
    ensure!(timestamp >= 1_692_803_367, "Date predates quicknet");
    Ok(((timestamp - 1_692_803_367 + 2) / 3 + 1) as u64)
}
pub fn mul(a: u128, b: u128, modulus: u128) -> u128 {
    if let Some(product) = a.checked_mul(b) {
        return product % modulus;
    }
    ((BigUint::from(a) * BigUint::from(b)) % BigUint::from(modulus))
        .try_into()
        .expect("Remainder fits in u128")
}
fn sub(a: u128, b: u128, m: u128) -> u128 {
    (a + m - b) % m
}
fn inv(a: u128, m: u128) -> Option<u128> {
    let (mut a, mut b, mut x, mut y) = (a, m, 1i128, 0i128);
    while b != 0 {
        let q = a / b;
        (a, b) = (b, a % b);
        (x, y) = (y, x - q as i128 * y);
    }
    (a == 1).then(|| x.rem_euclid(m as i128) as u128)
}

#[derive(Clone, Debug)]
pub struct Curve {
    pub id: String,
    pub bits: u32,
    pub p: u128,
    pub n: u128,
    b: u128,
    pub g: Point,
}
impl Curve {
    pub fn load(id: &str) -> Result<Self> {
        static CURVES: LazyLock<Value> =
            LazyLock::new(|| serde_json::from_str(include_str!("../curves.json")).unwrap());
        let c = &CURVES[id];
        Ok(Self {
            id: id.into(),
            bits: integer(&c["bits"])? as u32,
            p: hex(&c["p"])?,
            n: hex(&c["n"])?,
            b: hex(&c["b"])?,
            g: (hex(&c["gx"])?, hex(&c["gy"])?),
        })
    }
    fn width(&self) -> usize {
        self.bits.div_ceil(8) as usize
    }
    fn valid(&self, (x, y): Point) -> bool {
        let p = self.p;
        x < p
            && y < p
            && mul(y, y, p) == (sub(mul(mul(x, x, p), x, p), mul(3, x, p), p) + self.b) % p
    }
    fn add(&self, a: Option<Point>, b: Option<Point>) -> Option<Point> {
        let (Some((x, y)), Some((u, v))) = (a, b) else {
            return a.or(b);
        };
        let p = self.p;
        let (num, den) = if x == u {
            if (y + v) % p == 0 {
                return None;
            }
            (sub(mul(3, mul(x, x, p), p), 3, p), (2 * y) % p)
        } else {
            (sub(v, y, p), sub(u, x, p))
        };
        let slope = mul(num, inv(den, p)?, p);
        let z = sub(sub(mul(slope, slope, p), x, p), u, p);
        Some((z, sub(mul(slope, sub(x, z, p), p), y, p)))
    }
    pub fn times(&self, mut k: u128, q: Point) -> Option<Point> {
        let mut result = None;
        let mut point = Some(q);
        while k != 0 {
            if k & 1 != 0 {
                result = self.add(result, point)
            }
            point = self.add(point, point);
            k >>= 1;
        }
        result
    }
    pub fn compressed(&self, (x, y): Point) -> String {
        format!("{:02x}{x:0width$x}", 2 + (y & 1), width = 2 * self.width())
    }
}

pub fn canonical(curve: &Curve, round: u64, handle: &str) -> Result<String> {
    ensure!(
        round > 0
            && (1..=15).contains(&handle.len())
            && handle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "Invalid challenge identity or handle"
    );
    Ok(format!("ecdlp.live|v1|{}|{round}|{handle}", curve.id))
}
fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}
fn bits_to_int(hash: &[u8; 32], bits: u32) -> u128 {
    let width = bits.div_ceil(8) as usize;
    let mut bytes = [0; 16];
    bytes[16 - width..].copy_from_slice(&hash[..width]);
    u128::from_be_bytes(bytes) >> (width as u32 * 8 - bits)
}
pub fn sign(curve: &Curve, secret: u128, message: &str, attempt: u64) -> Result<String> {
    let n = curve.n;
    ensure!(
        secret > 0 && secret < n && attempt <= 10,
        "Invalid signing input"
    );
    let bits = n.ilog2() + 1;
    let width = bits.div_ceil(8) as usize;
    let hash = Sha256::digest(message).into();
    let z = bits_to_int(&hash, bits) % n;
    let seed = [
        &secret.to_be_bytes()[16 - width..],
        &z.to_be_bytes()[16 - width..],
    ]
    .concat();
    let mut nonces = NonceStream::new(&seed);
    let mut index = 0;
    loop {
        let k = bits_to_int(&nonces.candidate(), bits);
        if k > 0 && k < n {
            if index >= attempt {
                let r = curve.times(k, curve.g).context("Invalid nonce point")?.0 % n;
                let s = mul(
                    inv(k, n).context("Noninvertible nonce")?,
                    (z + mul(r, secret, n)) % n,
                    n,
                );
                if r != 0 && s != 0 {
                    let s = s.min(n - s);
                    let width = 2 * curve.width();
                    return Ok(format!("{r:0width$x}{s:0width$x}"));
                }
            }
            index += 1;
        }
        nonces.reject();
    }
}

pub(crate) struct NonceStream {
    key: [u8; 32],
    value: [u8; 32],
}
impl NonceStream {
    pub(crate) fn new(seed: &[u8]) -> Self {
        let mut stream = Self {
            key: [0; 32],
            value: [1; 32],
        };
        for tag in [0, 1] {
            stream.key = hmac(&stream.key, &[&stream.value, &[tag], seed]);
            stream.value = hmac(&stream.key, &[&stream.value]);
        }
        stream
    }

    pub(crate) fn candidate(&mut self) -> [u8; 32] {
        self.value = hmac(&self.key, &[&self.value]);
        self.value
    }

    fn reject(&mut self) {
        self.key = hmac(&self.key, &[&self.value, &[0]]);
        self.value = hmac(&self.key, &[&self.value]);
    }
}

pub fn verify(c: &Curve, q: Point, message: &str, signature: &str) -> bool {
    let w = c.width() * 2;
    if signature.len() != 2 * w
        || !signature.bytes().all(|b| b.is_ascii_hexdigit())
        || !c.valid(q)
        || c.times(c.n, q).is_some()
    {
        return false;
    }
    let r = u128::from_str_radix(&signature[..w], 16).unwrap();
    let s = u128::from_str_radix(&signature[w..], 16).unwrap();
    if r == 0 || r >= c.n || s == 0 || s > c.n / 2 {
        return false;
    }
    let Some(inverse) = inv(s, c.n) else {
        return false;
    };
    let z = bits_to_int(&Sha256::digest(message).into(), c.n.ilog2() + 1) % c.n;
    c.add(
        c.times(mul(z, inverse, c.n), c.g),
        c.times(mul(r, inverse, c.n), q),
    )
    .is_some_and(|p| p.0 % c.n == r)
}

#[derive(Clone, Debug)]
pub struct Target {
    pub curve: Curve,
    pub round: u64,
    pub point: Point,
}
impl Target {
    pub fn parse(data: &Value) -> Result<Self> {
        let c = &data["curve"];
        let curve = Curve::load(string(&c["id"])?)?;
        ensure!(
            c["track"] == "prime" && c["bits"] == curve.bits,
            "Invalid curve metadata"
        );
        let round = integer(&data["beacon"]["round"])?;
        ensure!(
            round == anchor(midnight(string(&data["beacon"]["utcDate"])?)?)?,
            "Wrong daily beacon round"
        );
        let key = &c["publicKey"];
        ensure!(
            key["curveId"] == curve.id && key["round"] == round,
            "Wrong public key identity"
        );
        let point = (hex(&key["xHex"])?, hex(&key["yHex"])?);
        ensure!(
            curve.valid(point)
                && curve.times(curve.n, point).is_none()
                && curve.compressed(point) == string(&key["compressedHex"])?.to_ascii_lowercase(),
            "Invalid public point"
        );
        Ok(Self {
            curve,
            round,
            point,
        })
    }
    pub fn expect(&self, id: &str, round: u64) -> Result<()> {
        ensure!(
            self.curve.id == id && self.round == round,
            "Challenge identity mismatch"
        );
        Ok(())
    }
    pub fn solution(&self, v: &Value) -> Result<u128> {
        let secret = hex(&v["scalarHex"])?;
        ensure!(
            v.get("curveId").is_none_or(|id| id == &self.curve.id)
                && v["round"] == self.round
                && (hex(&v["publicKeyX"])?, hex(&v["publicKeyY"])?) == self.point
                && secret > 0
                && secret < self.curve.n
                && self.curve.times(secret, self.curve.g) == Some(self.point),
            "Solution does not match target"
        );
        Ok(secret)
    }
    pub fn payload(
        &self,
        v: &Value,
        handle: &str,
        repo: &str,
        method: &str,
        attempt: u64,
        ms: Option<u64>,
    ) -> Result<Value> {
        let message = canonical(&self.curve, self.round, handle)?;
        let signature = sign(&self.curve, self.solution(v)?, &message, attempt)?;
        ensure!(
            verify(&self.curve, self.point, &message, &signature),
            "Independent signature verification failed"
        );
        let meta = format!("{repo} | {method}");
        ensure!(
            repo.starts_with("https://github.com/") && meta.chars().count() <= 140,
            "Invalid repository metadata"
        );
        let mut data = json!({"curve_id":self.curve.id,"round":self.round,"handle":handle,"signature_hex":signature,"public_key_hex":self.curve.compressed(self.point),"client_meta":meta});
        if let Some(ms) = ms {
            ensure!(ms <= 31_536_000_000, "Compute time outside API range");
            data["compute_ms"] = ms.into();
        }
        Ok(data)
    }
    pub fn proof(&self, v: &Value, handle: &str, repo: &str) -> Result<u64> {
        ensure!(
            v["handle"] == handle
                && v["round"] == self.round
                && v["curveId"] == self.curve.id
                && string(&v["publicKeyHex"])?
                    .eq_ignore_ascii_case(&self.curve.compressed(self.point))
                && string(&v["clientMeta"])?.contains(repo)
                && verify(
                    &self.curve,
                    self.point,
                    &canonical(&self.curve, self.round, handle)?,
                    string(&v["signatureHex"])?
                ),
            "Invalid accepted proof"
        );
        let id = integer(&v["id"])?;
        ensure!(id > 0, "Invalid proof ID");
        Ok(id)
    }
}

#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub body: Value,
    pub retry_after: Option<u64>,
}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {}: {}", self.status, self.body)
    }
}
impl std::error::Error for ApiError {}
pub fn request(path: &str, payload: Option<&Value>) -> Result<Value> {
    use std::io::Read;
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
        ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(30))
            .redirects(0)
            .build()
    });
    ensure!(
        path.starts_with("/api/") && !path.contains(['\n', '\r']),
        "Invalid request path"
    );
    let url = format!("{API}{path}");
    let request = AGENT
        .request(if payload.is_some() { "POST" } else { "GET" }, &url)
        .set("Accept", "application/json")
        .set(
            "User-Agent",
            "brianstrauch/ecdlp (+https://github.com/brianstrauch/ecdlp)",
        );
    let response = match payload {
        Some(data) => request.send_json(data),
        None => request.call(),
    };
    match response {
        Ok(r) => Ok(r.into_json()?),
        Err(ureq::Error::Status(status, r)) => {
            let retry_after = r.header("Retry-After").and_then(|value| value.parse().ok());
            let mut data = Vec::new();
            r.into_reader().take(16384).read_to_end(&mut data)?;
            Err(ApiError {
                status,
                retry_after,
                body: serde_json::from_slice(&data)
                    .unwrap_or_else(|_| json!({"error":String::from_utf8_lossy(&data)})),
            }
            .into())
        }
        Err(error) => Err(error.into()),
    }
}
pub fn fetch(id: &str, date: &str, round: u64) -> Result<(Value, Target)> {
    fetch_with(id, date, round, &request)
}
pub fn fetch_with(
    id: &str,
    date: &str,
    round: u64,
    api: &impl Fn(&str, Option<&Value>) -> Result<Value>,
) -> Result<(Value, Target)> {
    Curve::load(id)?;
    midnight(date)?;
    let data = api(&format!("/api/curve/{id}?date={date}"), None)?;
    let target = Target::parse(&data)?;
    target.expect(id, round)?;
    Ok((data, target))
}
