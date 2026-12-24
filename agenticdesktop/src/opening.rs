//! A web UI start's progress, from its script's stderr: `agd:step <name>`,
//! `agd:layer <digest> <bytes>` per image layer and `agd:pull <json>`, the engine's pull progress.

use serde_json::{Value, json};
use std::collections::HashMap;

/// The digits of a digest the engine names a layer by.
const ID: usize = 12;

#[derive(Default)]
pub struct Opening {
    step: String,
    /// Bytes fetched and in all, by layer.
    layers: HashMap<String, (u64, u64)>,
}

impl Opening {
    /// `None` when the line is not progress, else whether a new step began.
    pub fn line(&mut self, line: &str) -> Option<bool> {
        let (kind, rest) = line.strip_prefix("agd:")?.split_once(' ')?;
        let before = self.step().to_string();
        match kind {
            "step" => self.step = rest.trim().to_string(),
            "layer" => {
                let (digest, size) = rest.split_once(' ')?;
                let id = digest.strip_prefix("sha256:")?.get(..ID)?;
                let size = size.trim().parse().ok()?;
                self.layers.entry(id.to_string()).or_default().1 = size;
            }
            "pull" => self.pulled(&serde_json::from_str(rest).ok()?),
            _ => return None,
        }
        Some(self.step() != before)
    }

    fn pulled(&mut self, v: &Value) {
        let (Some(id), Some(status)) = (v["id"].as_str(), v["status"].as_str()) else {
            return;
        };
        let known = self.layers.contains_key(id);
        let bytes = |key: &str| v["progressDetail"][key].as_u64();
        match status {
            "Downloading" => {
                let layer = self.layers.entry(id.to_string()).or_default();
                if let Some(total) = bytes("total").filter(|t| *t > 0 && layer.1 == 0) {
                    layer.1 = total;
                }
                layer.0 = layer.0.max(bytes("current").unwrap_or(0));
            }
            "Verifying Checksum" | "Download complete" | "Extracting" | "Pull complete"
            | "Already exists"
                if known =>
            {
                let layer = self.layers.get_mut(id).unwrap();
                layer.0 = layer.0.max(layer.1);
            }
            _ => {}
        }
    }

    fn bytes(&self) -> (u64, u64) {
        self.layers.values().fold((0, 0), |(done, all), (d, t)| {
            (done + if *t > 0 { *d.min(t) } else { *d }, all + t)
        })
    }

    /// A download with every byte here is unpacking.
    fn step(&self) -> &str {
        let (done, total) = self.bytes();
        if self.step == "download" && total > 0 && done >= total {
            "unpack"
        } else {
            &self.step
        }
    }

    pub fn json(&self) -> Value {
        let (done, total) = self.bytes();
        json!({ "step": self.step(), "done": done, "total": total })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_is_the_bytes_of_all_the_images_layers() {
        let mut o = Opening::default();
        assert_eq!(o.line("Pulling fs layer"), None);
        assert_eq!(o.line("agd:step download"), Some(true));
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        o.line(&format!("agd:layer sha256:{a} 300")).unwrap();
        o.line(&format!("agd:layer sha256:{b} 100")).unwrap();
        let pull = |o: &mut Opening, id: &str, status: &str, detail: &str| {
            o.line(&format!(
                r#"agd:pull {{"status":"{status}","progressDetail":{{{detail}}},"id":"{}"}}"#,
                &id[..12]
            ))
        };
        let half = r#""current":150,"total":300"#;
        assert_eq!(pull(&mut o, &a, "Downloading", half), Some(false));
        assert_eq!(o.json(), json!({"step":"download","done":150,"total":400}));
        // Here already, from another image.
        pull(&mut o, &b, "Already exists", "");
        assert_eq!(o.json()["done"], 250);
        assert_eq!(pull(&mut o, &a, "Download complete", ""), Some(true));
        assert_eq!(o.json(), json!({"step":"unpack","done":400,"total":400}));
        assert_eq!(o.line("agd:step sandbox"), Some(true));
        assert_eq!(o.json()["step"], "sandbox");
    }

    #[test]
    fn without_the_layers_the_engines_own_totals_count() {
        let mut o = Opening::default();
        o.line("agd:step download");
        o.line(r#"agd:pull {"status":"Downloading","progressDetail":{"current":5,"total":10},"id":"abc"}"#);
        assert_eq!(o.json(), json!({"step":"download","done":5,"total":10}));
        assert_eq!(o.line("agd:pull not json"), None);
        assert_eq!(o.line("agd:layer x"), None);
    }
}
