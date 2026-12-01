use serde_json::Value;
use sha2::{Digest, Sha256};

fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter()
        .map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug)]
pub struct Observation {
    pub id: String,
    pub document: usize,
    pub pointer: String,
    pub types: Vec<String>,
}

#[derive(Debug)]
pub struct Passage {
    pub id: String,
    pub heading: String,
    pub text: String,
}

#[derive(Debug)]
pub struct SourceInventory {
    pub source_url: String,
    pub source_sha256: String,
    pub observations: Vec<Observation>,
    pub passages: Vec<Passage>,
    documents: Vec<Value>,
}

fn index_values(
    value: &Value, path: &str, document: usize,
    origin: &str, rows: &mut Vec<Observation>,
) {
    if let Some(obj) = value.as_object() {
        let types: Vec<String> = match obj.get("@type") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned).collect(),
            _ => vec![],
        };

        if !types.is_empty() {
            rows.push(Observation {
                id: hash(&format!("{origin}:{path}")),
                document,
                pointer: path.to_owned(),
                types,
            });
        }

        for (key, child) in obj {
            let escaped = key.replace('~',"~0").replace('/',"~1");
            index_values(child,&format!("{path}/{escaped}"),
                document,origin,rows);
        }
    } else if let Some(array) = value.as_array() {
        for (i,child) in array.iter().enumerate() {
            index_values(child,&format!("{path}/{i}"),
                document,origin,rows);
        }
    }
}

impl SourceInventory {
    fn add_document(&mut self, value: Value, origin: &str) {
        let key = format!("{}:{}:{}",
            self.source_url,self.source_sha256,origin);

        index_values(&value,"",self.documents.len(),
            &key,&mut self.observations);

        self.documents.push(value);
    }

    pub fn value(&self, row: &Observation) -> Option<&Value> {
        self.documents.get(row.document)?.pointer(&row.pointer)
    }
}

pub fn extract(
    url: &str, raw: &str, mime: &str,
) -> SourceInventory {
    let mut inventory = SourceInventory {
        source_url: url.into(),
        source_sha256: hash(raw),
        observations: vec![],
        passages: vec![],
        documents: vec![],
    };

    if mime.contains("json") {
        if let Ok(value) = serde_json::from_str::<Value>(raw) {
            inventory.add_document(value,"body");
        }
        return inventory;
    }

    let doc = dom_query::Document::from(raw);

    for (i,script) in doc.select("script").iter().enumerate() {
        let kind = script.attr("type")
            .map(|v|v.to_string()).unwrap_or_default();

        if !kind.to_ascii_lowercase().contains("ld+json") {
            continue;
        }

        if let Ok(value) = serde_json::from_str::<Value>(
            &script.text().to_string()
        ) {
            inventory.add_document(value,&format!("script:{i}"));
        }
    }

    doc.select(
        "script,style,noscript,template,svg,canvas,nav,header,footer"
    ).remove();

    let mut heading = String::new();

    for (i,block) in doc.select(
        "h1,h2,h3,h4,h5,h6,p,li,dt,dd,tr"
    ).iter().enumerate() {
        let text = block.text().split_whitespace()
            .collect::<Vec<_>>().join(" ");

        if text.is_empty() {
            continue;
        }

        if block.is("h1,h2,h3,h4,h5,h6") {
            heading = text;
            continue;
        }

        inventory.passages.push(Passage {
            id: hash(&format!("{}:{}:block:{i}",
                url,inventory.source_sha256)),
            heading: heading.clone(),
            text,
        });
    }

    inventory
}

use crate::core::node_evidence_decision_v1::EvidenceState;
use EvidenceState::*;

pub(crate) fn event(value: &Value) -> bool {
    let t = value.get("@type");
    match t {
        Some(Value::String(s)) => s.ends_with("Event"),
        Some(Value::Array(a)) => a.iter()
            .filter_map(Value::as_str)
            .any(|s| s.ends_with("Event")),
        _ => false,
    }
}

pub(crate) fn day(s: &str) -> Option<&str> {
    let d = s.get(..10)?;
    let b = d.as_bytes();

    if b[4]!=b'-' || b[7]!=b'-' ||
        !b.iter().enumerate().all(|(i,c)|
            i==4 || i==7 || c.is_ascii_digit()
        ) {
        return None;
    }

    let y: u32 = d[..4].parse().ok()?;
    let m: usize = d[5..7].parse().ok()?;
    let n: u32 = d[8..10].parse().ok()?;
    let leap = y%4==0 && (y%100!=0 || y%400==0);
    let days = [31,if leap {29} else {28},
                31,30,31,30,31,31,30,31,30,31];

    if m==0 || m>12 || n==0 || n>days[m-1] {
        return None;
    }

    Some(d)
}

pub(crate) fn price_known(v: &Value) -> bool {
    let known = |offer: &Value| {
        let p = offer.get("price").and_then(|v|
            v.as_f64().or_else(|| v.as_str()?.parse().ok())
        );

        p.map(|p|p.is_finite() && p>=0.0).unwrap_or(false)
            && offer["priceCurrency"].as_str()
                .map(|s|s.len()==3 &&
                    s.bytes().all(|b|b.is_ascii_uppercase()))
                .unwrap_or(false)
    };

    match v.get("offers") {
        Some(Value::Array(a)) => a.iter().any(known),
        Some(o) => known(o),
        None => false,
    }
}

pub(crate) fn date_state(v: &Value, from: &str, to: &str) -> EvidenceState {
    let Some(start) = v["startDate"].as_str().and_then(day)
        else { return MissingEvidence; };

    let end = match v["endDate"].as_str() {
        Some(s) => match day(s) {
            Some(d) => d,
            None => return ConflictingEvidence,
        },
        None => start,
    };

    if end<start {
        ConflictingEvidence
    } else if end<from || start>to {
        Contradicted
    } else if start<from {
        MissingEvidence
    } else {
        Supported
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::node_evidence_decision_v1::{
        decide, EvidenceState
    };
    use EvidenceState::*;

    #[test]
    fn native_inventory_preserves_source_binding() {
        let raw = r#"<html><head>
        <script type="application/ld+json">
        {"@graph":[
          {"@type":"Event","name":"Example event"},
          {"@type":"Product","name":"Example product"}
        ]}
        </script></head><body>
        <h2>Details</h2><p>Relevant information.</p>
        </body></html>"#;

        let inv = extract("https://example.invalid",raw,"text/html");

        assert_eq!(inv.observations.len(),2);
        assert_eq!(inv.value(&inv.observations[0]).unwrap()["name"],
            "Example event");
        assert_ne!(inv.observations[0].id,inv.observations[1].id);
        assert!(inv.passages.iter().any(|p|p.heading=="Details"));

        assert_eq!(day("2026-02-30"),None);
        assert_eq!(day("2028-02-29"),Some("2028-02-29"));
    }

    #[test]
    #[ignore = "Replay actual captured sources"]
    fn native_inventory_replay() {
        let started = std::time::Instant::now();
        let home = std::path::PathBuf::from(
            std::env::var("HOME").unwrap());

        let request = std::fs::read_to_string(
            "/tmp/swarm-original-collection-request.txt").unwrap();

        let city = request.lines()
            .find_map(|l|l.strip_prefix("City:")).unwrap()
            .split(',').next().unwrap().trim();

        let dates: Vec<&str> = request.lines()
            .find_map(|l|l.strip_prefix("Dates:")).unwrap()
            .split_whitespace().filter_map(day).collect();

        assert!(dates.len()>=2);
        let (from,to) = (dates[0],dates[1]);

        let fixture: Value = serde_json::from_slice(
            &std::fs::read(home.join(
                "swarm-autonomous-live-evidence.json"
            )).unwrap()).unwrap();

        let mut counts = std::collections::BTreeMap::new();
        let mut observations = 0;
        let mut passages = 0;
        let mut eligible = 0;

        for source in fixture[0]["sources"].as_array().unwrap() {
            let url = source["url"].as_str().unwrap();
            let raw = source["raw"].as_str().unwrap();
            let mime = source["mime"].as_str().unwrap_or("text/html");

            let inv = extract(url,raw,mime);

            assert_eq!(inv.source_sha256,
                source["raw_sha256"].as_str().unwrap());

            observations += inv.observations.len();
            passages += inv.passages.len();

            for row in &inv.observations {
                let v = inv.value(row).unwrap();

                if !event(v) {
                    continue;
                }

                let date = date_state(v,from,to);

                if date==Contradicted {
                    continue;
                }

                let location = match v.pointer(
                    "/location/address/addressLocality"
                ).and_then(Value::as_str) {
                    Some(s) if s.eq_ignore_ascii_case(city) => Supported,
                    Some(_) => Contradicted,
                    None => MissingEvidence,
                };

                let budget = if price_known(v) {
                    RequiresJudgment
                } else {
                    MissingEvidence
                };

                let status = match v["eventStatus"].as_str() {
                    Some(s) if s.ends_with("EventCancelled") => Contradicted,
                    Some(s) if s.ends_with("EventScheduled") => Supported,
                    Some(_) => RequiresJudgment,
                    None => AllowedUnknown,
                };

                let name = if v["name"].as_str()
                    .map(|s|!s.trim().is_empty()).unwrap_or(false) {
                    Supported
                } else {
                    MissingEvidence
                };

                let action = decide(
                    &[name,date,location,budget,status],true,true
                );

                eligible+=1;
                *counts.entry(format!("{action:?}")).or_insert(0)+=1;

                println!(
                    "EVENT={} | DATE={date:?} | LOCATION={location:?} | BUDGET={budget:?} | ACTION={action:?}",
                    v["name"].as_str().unwrap_or("unknown")
                );
            }
        }

        println!("NATIVE_STRUCTURED_OBSERVATIONS={observations}");
        println!("NATIVE_PROSE_PASSAGES={passages}");
        println!("EVENTS_ASSESSED={eligible}");
        println!("DECISIONS={counts:?}");
        println!("NATIVE_PROCESSING_MS={}",started.elapsed().as_millis());
        println!("NEURAL_INFERENCE_CALLS=0");

        assert!(observations>0 && passages>0 && eligible>0);
    }
}
