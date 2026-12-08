use crate::{
    client::{self, ApiError, Curve, Target, BITS, HANDLE, METHOD, REPO},
    state::{atomic, read, Timing},
    submission::Publisher,
};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::{cell::RefCell, path::Path};

pub const ROUND: u64 = 34599412;
pub fn fixture(bits: u32, round: u64, date: &str) -> (Value, Value) {
    let curve = Curve::load(&format!("ecdlp-{bits}")).unwrap();
    let secret = 1234567;
    let (x, y) = curve.times(secret, curve.g).unwrap();
    (
        json!({"beacon":{"round":round,"utcDate":date},"curve":{"id":curve.id,"track":"prime","bits":bits,
        "publicKey":{"curveId":curve.id,"round":round,"xHex":format!("{x:x}"),"yHex":format!("{y:x}"),"compressedHex":curve.compressed((x,y))}}}),
        json!({"curveId":curve.id,"round":round,"scalarHex":format!("{secret:x}"),"publicKeyX":format!("{x:x}"),"publicKeyY":format!("{y:x}")}),
    )
}
fn test_target() -> (Target, Value) {
    let (challenge, solution) = fixture(36, ROUND, "2026-12-07");
    (Target::parse(&challenge).unwrap(), solution)
}
fn publisher<'a>(target: &'a Target, dir: &'a Path) -> Publisher<'a> {
    Publisher {
        target,
        directory: dir,
        handle: HANDLE,
        repo: REPO,
        method: METHOD,
    }
}
fn bundle(payload: &Value) -> Value {
    json!({"drand":{"round":payload["round"]},
        "curve":{"id":payload["curve_id"],"derivedPublicKey":{"compressedHex":payload["public_key_hex"]}},
        "proof":{"id":123,"curveId":payload["curve_id"],"handle":payload["handle"],
        "canonicalMessage":format!("ecdlp.live|v1|{}|{}|{}",payload["curve_id"].as_str().unwrap(),payload["round"],HANDLE),
        "signatureHex":payload["signature_hex"],"clientMeta":payload["client_meta"],"computeMsSelfReported":payload["compute_ms"]}})
}
fn api_error(status: u16, body: Value, retry: Option<u64>) -> anyhow::Error {
    ApiError {
        status,
        body,
        retry_after: retry,
    }
    .into()
}

#[test]
fn signing_matches_the_previous_client_on_all_five_curves() -> Result<()> {
    let expected = [
        ["00de70d74f05b7d12fd8", "03f93f52dd0650c2d167"],
        [
            "06b02bd5ca1f750227cebcf34a3f",
            "0df8bb7365799e03386c225361ad",
        ],
        [
            "27c61e98943174af2652ef80dd67ecc4",
            "c23047d13ae1a82160c46f459eb34068",
        ],
        [
            "5eda88df03ca80b552f57aa09586576e7a998120",
            "1c81cd9eb51e9364dd5576179b6d8f6f6a85805b",
        ],
        [
            "29144a8984f33979ed11302a7e8544920323225b8ba3fb76",
            "b33a71440eb7f501898418f82bca67fb9490e91c045682bf",
        ],
    ];
    for (bits, signatures) in BITS.into_iter().zip(expected) {
        let (data, result) = fixture(bits, ROUND, "2026-12-07");
        let target = Target::parse(&data)?;
        for (attempt, signature) in signatures.into_iter().enumerate() {
            let payload = target.payload(&result, HANDLE, REPO, METHOD, attempt as u64, None)?;
            assert_eq!(payload["signature_hex"], signature);
            let message = client::canonical(&target.curve, ROUND, HANDLE)?;
            assert!(client::verify(
                &target.curve,
                target.point,
                &message,
                signature
            ));
            for (round, handle) in [(ROUND, "someone_else"), (ROUND + 1, HANDLE)] {
                assert!(!client::verify(
                    &target.curve,
                    target.point,
                    &client::canonical(&target.curve, round, handle)?,
                    signature
                ));
            }
        }
    }
    Ok(())
}
#[test]
fn rejects_wrong_scalar_point_or_round() {
    let (challenge, mut result) = fixture(36, ROUND, "2026-12-07");
    result["scalarHex"] = "1".into();
    assert!(Target::parse(&challenge)
        .unwrap()
        .solution(&result)
        .is_err());
    for key in ["round", "xHex"] {
        let mut bad = challenge.clone();
        bad["curve"]["publicKey"][key] = 0.into();
        assert!(Target::parse(&bad).is_err());
    }
    let mut bad = challenge;
    bad["beacon"]["round"] = (ROUND + 1).into();
    assert!(Target::parse(&bad).is_err());
}
#[test]
fn rejects_high_s_and_truncated_signature() -> Result<()> {
    let (target, _) = test_target();
    let message = client::canonical(&target.curve, ROUND, HANDLE)?;
    let signature = client::sign(&target.curve, 1234567, &message, 0)?;
    let (r, s) = signature.split_at(signature.len() / 2);
    let high = target.curve.n - u128::from_str_radix(s, 16)?;
    assert!(!client::verify(
        &target.curve,
        target.point,
        &message,
        &format!("{r}{high:010x}")
    ));
    assert!(!client::verify(
        &target.curve,
        target.point,
        &message,
        &signature[..signature.len() - 2]
    ));
    Ok(())
}
#[test]
fn lost_post_response_reuses_the_exact_payload_and_reconciles_receipt() -> Result<()> {
    let (target, result) = test_target();
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let publish = publisher(&target, dir);
    Timing::begin(dir)?.finish(dir, 1.2345, true)?;
    let sent = RefCell::new(None::<Value>);
    let post = |path: &str, payload: Option<&Value>| -> Result<Value> {
        if path == "/api/submissions" {
            let mut saved = sent.borrow_mut();
            if let Some(saved) = saved.as_ref() {
                assert_eq!(Some(saved), payload);
                return Err(api_error(409, json!({"existingId":123}), None));
            }
            *saved = payload.cloned();
            bail!("Simulated lost response");
        }
        Ok(bundle(sent.borrow().as_ref().unwrap()))
    };
    assert!(publish.publish(&result, post).is_err());
    assert_eq!(sent.borrow().as_ref().unwrap()["compute_ms"], 1235);
    Timing::begin(dir)?.finish(dir, 10., true)?;
    let receipt = publish.publish(&result, post)?;
    assert_eq!(receipt["proof_url"], "https://ecdlp.live/proof/123");
    assert_eq!(receipt["proof"]["computeMsSelfReported"], 1235);
    publish.publish(&result, |path, payload| {
        assert_eq!(path, "/api/proof/123/bundle");
        assert!(payload.is_none());
        Ok(bundle(sent.borrow().as_ref().unwrap()))
    })?;
    Ok(())
}
#[test]
fn nonce_conflict_persists_the_next_signature() -> Result<()> {
    let (target, result) = test_target();
    let tmp = tempfile::tempdir()?;
    Timing::begin(tmp.path())?.finish(tmp.path(), 2.5, true)?;
    let expected = target.payload(&result, HANDLE, REPO, METHOD, 1, Some(2500))?;
    let error = publisher(&target, tmp.path()).publish(&result, |_, _| {
        Err(api_error(
            409,
            json!({"code":"reused_nonce","existingId":999}),
            None,
        ))
    });
    assert!(error.is_err());
    let pending = read(&tmp.path().join("submission.json"))?;
    assert_eq!(pending["attempt"], 1);
    assert_eq!(pending["payload"], expected);
    Ok(())
}
#[test]
fn successful_post_checks_public_proof_and_compute_time() -> Result<()> {
    let (target, result) = test_target();
    let tmp = tempfile::tempdir()?;
    Timing::begin(tmp.path())?.finish(tmp.path(), 2.75, true)?;
    let saved = RefCell::new(Value::Null);
    let receipt=publisher(&target,tmp.path()).publish(&result,|_,p| {
        if let Some(v)=p {
            *saved.borrow_mut()=v.clone();
            Ok(json!({"ok":true,"submission":{"id":123,"curveId":v["curve_id"],"round":v["round"],"handle":v["handle"],
            "signatureHex":v["signature_hex"],"publicKeyHex":v["public_key_hex"],"computeMs":v["compute_ms"]}}))
        } else {Ok(bundle(&saved.borrow()))}
    })?;
    assert_eq!(receipt["proof"]["computeMsSelfReported"], 2750);
    Ok(())
}
#[test]
fn wrong_public_compute_time_or_repository_cannot_create_a_receipt() -> Result<()> {
    for field in ["computeMsSelfReported", "clientMeta"] {
        let (target, result) = test_target();
        let tmp = tempfile::tempdir()?;
        Timing::begin(tmp.path())?.finish(tmp.path(), 1., true)?;
        let payload = target.payload(&result, HANDLE, REPO, METHOD, 0, Some(1000))?;
        let error = publisher(&target, tmp.path()).publish(&result, |_, p| {
            if p.is_some() {
                return Err(api_error(409, json!({"existingId":123}), None));
            }
            let mut proof = bundle(&payload);
            proof["proof"][field] = "incorrect".into();
            Ok(proof)
        });
        assert!(error.is_err());
        assert!(!tmp.path().join("receipt.json").exists());
    }
    Ok(())
}
#[test]
fn rate_limit_retains_pending_submission() -> Result<()> {
    let (target, result) = test_target();
    let tmp = tempfile::tempdir()?;
    let error = publisher(&target, tmp.path())
        .publish(&result, |_, _| {
            Err(api_error(429, json!({"error":"rate limit"}), Some(60)))
        })
        .unwrap_err();
    assert_eq!(crate::runner::api_delay(&error), 60);
    assert!(tmp.path().join("submission.json").exists());
    assert!(!tmp.path().join("receipt.json").exists());
    Ok(())
}
#[test]
fn compute_time_range_and_atomic_replacement() -> Result<()> {
    let (target, result) = test_target();
    for ms in [0, 31_536_000_000] {
        assert_eq!(
            target.payload(&result, HANDLE, REPO, METHOD, 0, Some(ms))?["compute_ms"],
            ms
        );
    }
    assert!(target
        .payload(&result, HANDLE, REPO, METHOD, 0, Some(31_536_000_001))
        .is_err());
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("status.json");
    atomic(&path, &json!({"a":1}))?;
    atomic(&path, &json!({"b":2}))?;
    assert_eq!(read(&path)?, json!({"b":2}));
    assert_eq!(std::fs::read_dir(tmp.path())?.count(), 1);
    Ok(())
}
#[test]
fn timing_rounds_total_once_and_rejects_partial_search_time() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    for duration in [1.2502, 2.5002, 0.0002] {
        let timing = Timing::begin(dir)?;
        assert_eq!(Timing::milliseconds(dir, &json!({}))?, None);
        timing.finish(dir, duration, true)?;
    }
    assert_eq!(
        Timing::milliseconds(dir, &json!({"searchSeconds":3}))?,
        Some(3751)
    );
    assert_eq!(
        Timing::milliseconds(dir, &json!({"searchSeconds":9}))?,
        None
    );
    assert_eq!(read(&dir.join("worker-timing.json"))?["invocations"], 3);
    Ok(())
}
#[test]
fn incomplete_timing_stays_incomplete_after_resume() -> Result<()> {
    for (name, history) in [
        ("checkpoint.bin", Value::Null),
        ("solution.json", json!({})),
        (
            "worker-timing.json",
            json!({"completed_process_seconds":10,"invocations":1}),
        ),
        ("timing.json", json!({"complete":false})),
    ] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        atomic(&dir.join(name), &history)?;
        Timing::begin(dir)?.finish(dir, 1., true)?;
        assert_eq!(Timing::milliseconds(dir, &json!({}))?, None);
    }
    for observed in [false, true] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let timing = Timing::begin(dir)?;
        if !observed {
            timing.finish(dir, 1., false)?;
        }
        Timing::begin(dir)?.finish(dir, 2., true)?;
        assert_eq!(Timing::milliseconds(dir, &json!({}))?, None);
    }
    Ok(())
}
#[test]
fn invalid_duration_leaves_timing_active() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    for seconds in [-1., f64::NAN, f64::INFINITY] {
        assert!(Timing::begin(dir)?.finish(dir, seconds, true).is_err());
        assert_eq!(read(&dir.join("worker-timing.json"))?["active"], true);
    }
    Ok(())
}

#[test]
fn rfc6979_p256_sha256_nonce_vector() -> Result<()> {
    use num_bigint::BigUint;
    use sha2::{Digest, Sha256};

    let secret = hex::decode("C9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721")?;
    let n = BigUint::from_bytes_be(&hex::decode(
        "FFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551",
    )?);
    let z = (BigUint::from_bytes_be(&Sha256::digest(b"sample")) % n).to_bytes_be();
    let mut seed = secret;
    seed.resize(64 - z.len(), 0);
    seed.extend(z);
    let candidate = client::NonceStream::new(&seed).candidate();
    assert_eq!(
        hex::encode_upper(candidate),
        "A6E3C57DD01ABE90086538398355DD4C3B17AA873382B0F24D6129493D8AAD60"
    );
    Ok(())
}
