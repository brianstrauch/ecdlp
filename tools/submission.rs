use crate::{
    client::{self, ApiError, Target, API},
    now,
    state::{atomic, read, Timing},
};
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::path::Path;

pub struct Publisher<'a> {
    pub target: &'a Target,
    pub directory: &'a Path,
    pub handle: &'a str,
    pub repo: &'a str,
    pub method: &'a str,
}
impl Publisher<'_> {
    pub fn accept(
        &self,
        id: u64,
        ms: Option<u64>,
        api: impl Fn(&str, Option<&Value>) -> Result<Value>,
    ) -> Result<Value> {
        ensure!(id > 0, "Invalid proof ID");
        let bundle = api(&format!("/api/proof/{id}/bundle"), None)?;
        let mut proof = bundle["proof"].clone();
        ensure!(proof.is_object(), "Missing proof object");
        proof["round"] = bundle["drand"]["round"].clone();
        proof["publicKeyHex"] = bundle["curve"]["derivedPublicKey"]["compressedHex"].clone();
        ensure!(
            proof["curveId"] == bundle["curve"]["id"]
                && proof["canonicalMessage"]
                    == client::canonical(&self.target.curve, self.target.round, self.handle)?,
            "Proof bundle identity mismatch"
        );
        ensure!(
            self.target.proof(&proof, self.handle, self.repo)? == id,
            "Proof ID mismatch"
        );
        if let Some(ms) = ms {
            ensure!(
                proof["computeMsSelfReported"] == ms,
                "Accepted proof compute time mismatch"
            )
        }
        let receipt =
            json!({"proof":proof,"proof_url":format!("{API}/proof/{id}"),"checked_at":now()});
        atomic(&self.directory.join("receipt.json"), &receipt)?;
        Ok(receipt)
    }
    pub fn publish(
        &self,
        result: &Value,
        api: impl Fn(&str, Option<&Value>) -> Result<Value>,
    ) -> Result<Value> {
        self.target.solution(result)?;
        let path = self.directory.join("submission.json");
        let payload = |attempt, ms| {
            self.target
                .payload(result, self.handle, self.repo, self.method, attempt, ms)
        };
        let mut pending = if path.exists() {
            let saved = read(&path)?;
            ensure!(
                saved["payload"]
                    == payload(
                        client::integer(&saved["attempt"])?,
                        saved["payload"]["compute_ms"].as_u64()
                    )?,
                "Saved submission does not match configuration"
            );
            saved
        } else {
            let data = json!({"attempt":0,"created_at":now(),"payload":payload(0,Timing::milliseconds(self.directory,result)?)?});
            atomic(&path, &data)?;
            data
        };
        let ms = pending["payload"]["compute_ms"].as_u64();
        if let Some(id) = pending["accepted_id"].as_u64() {
            return self.accept(id, ms, api);
        }
        let id = match api("/api/submissions", Some(&pending["payload"])) {
            Ok(reply) => {
                ensure!(reply["ok"] == true, "Response did not confirm acceptance");
                let accepted = &reply["submission"];
                for (camel, snake) in [
                    ("curveId", "curve_id"),
                    ("round", "round"),
                    ("handle", "handle"),
                    ("signatureHex", "signature_hex"),
                    ("publicKeyHex", "public_key_hex"),
                ] {
                    ensure!(
                        accepted[camel] == pending["payload"][snake],
                        "Submission response identity mismatch"
                    );
                }
                if let Some(ms) = ms {
                    ensure!(
                        accepted["computeMs"] == ms,
                        "Submission response compute time mismatch"
                    )
                }
                let id = client::integer(&accepted["id"])?;
                pending["response"] = reply;
                id
            }
            Err(error) => match error.downcast_ref::<ApiError>() {
                Some(e) if e.status == 409 && e.body["code"] == "reused_nonce" => {
                    let attempt = client::integer(&pending["attempt"])? + 1;
                    atomic(
                        &path,
                        &json!({"attempt":attempt,"created_at":now(),"payload":payload(attempt,ms)?}),
                    )?;
                    bail!("Nonce already used. A new deterministic candidate was saved");
                }
                Some(e) if e.status == 409 && e.body["existingId"].as_u64().is_some() => {
                    client::integer(&e.body["existingId"])?
                }
                _ => return Err(error),
            },
        };
        ensure!(id > 0, "Invalid accepted proof ID");
        pending["accepted_id"] = id.into();
        atomic(&path, &pending)?;
        self.accept(id, ms, api)
    }
}
