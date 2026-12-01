use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

use crate::core::node_evidence_inventory_v1::{
    SourceInventory, event, day, date_state, price_known
};

use crate::core::node_evidence_decision_v1::{
    decide, EvidenceState::*, NextAction
};

#[derive(Debug)]
pub struct LocalCollectionPlan {
    pub city: String,
    pub start: String,
    pub end: String,
    pub interests: Vec<String>,
    pub budget: String,
    pub count: usize,
}

fn field<'a>(prompt: &'a str, key: &str) -> Option<&'a str> {
    let mut rows = prompt.lines()
        .filter_map(|l| l.trim_start().strip_prefix(key))
        .map(str::trim);

    let value = rows.next()?;

    if value.is_empty() || rows.next().is_some() {
        return None;
    }
    Some(value)
}

fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            if w.len()>3 && w.ends_with('s') {
                w[..w.len()-1].to_owned()
            } else {
                w.to_owned()
            }
        }).collect()
}

impl LocalCollectionPlan {
    pub fn parse(prompt: &str) -> Option<Self> {
        let city = field(prompt,"City:")?.to_owned();

        let dates: Vec<&str> = field(prompt,"Dates:")?
            .split_whitespace().filter_map(day).collect();

        if dates.is_empty() || dates.len()>2 {
            return None;
        }

        let start = dates[0].to_owned();
        let end = dates.last()?.to_string();

        if start>end {
            return None;
        }

        let interests: Vec<String> = field(prompt,"Interests:")?
            .split(',').map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned).collect();

        let count_rule = Regex::new(
            r"(?i)Give\s+(\d+)\s+ideas for a single day,\s+or\s+(\d+)\s+spread across the week"
        ).ok()?;

        let count: usize = count_rule.captures(prompt)?
            .get(if start==end {1} else {2})?
            .as_str().parse().ok()?;

        if count==0 || interests.is_empty() ||
            !prompt.contains("\"ideas\"") {
            return None;
        }

        Some(Self {
            city,start,end,interests,count,
            budget:field(prompt,"Budget:")?.to_owned()
        })
    }

    fn query(&self, subject: &str) -> Option<String> {
        let q = format!("{} {} through {} {}",
            self.city,self.start,self.end,subject);

        (q.chars().count()<=500 &&
            !q.chars().any(char::is_control)).then_some(q)
    }

    pub fn first_query(&self) -> Option<String> {
        self.query(&format!("{} events",self.interests.first()?))
    }

    pub(crate) fn tags(&self, v: &Value) -> Vec<String> {
        let text = format!("{} {} {}",
            v["name"].as_str().unwrap_or(""),
            v["genre"],v["category"]);

        let available = words(&text);
        let offline = v["eventAttendanceMode"].as_str()
            .map(|s|s.ends_with("OfflineEventAttendanceMode"))
            .unwrap_or(false);

        self.interests.iter().filter(|interest| {
            interest.split('/').any(|variant| {
                let mut required = words(variant);
                if offline { required.remove("live"); }

                !required.is_empty() &&
                    required.is_subset(&available)
            })
        }).cloned().collect()
    }

    pub fn next_search(
        &self,
        inventories: &[&SourceInventory],
        seen: &HashSet<String>,
    ) -> Option<String> {
        let city = self.city.split(',').next()?.trim();
        let mut covered = BTreeSet::new();
        let mut candidates = BTreeSet::new();
        let mut missing_queries = Vec::new();

        let unseen = |q: &String|
            !seen.contains(&q.to_ascii_lowercase());

        for inv in inventories {
            for row in &inv.observations {
                let Some(v) = inv.value(row) else {continue};
                if !event(v) {continue}

                let Some(name) = v["name"].as_str()
                    .filter(|s|!s.trim().is_empty()) else {continue};

                let tags = self.tags(v);
                if tags.is_empty() {continue}

                let date = date_state(v,&self.start,&self.end);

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
                    Some(s) if s.ends_with("EventScheduled") => Supported,
                    Some(s) if s.ends_with("EventCancelled") => Contradicted,
                    Some(_) => ConflictingEvidence,
                    None => AllowedUnknown,
                };

                let action = decide(
                    &[date,location,budget,status],true,true
                );

                if action==NextAction::Reject {continue}

                if date==Supported && location==Supported &&
                    status!=ConflictingEvidence {
                    candidates.insert(name.to_lowercase());
                    covered.extend(tags);
                }

                if action==NextAction::Retrieve {
                    let mut missing = Vec::new();

                    if date!=Supported {missing.push("event dates");}
                    if location!=Supported {missing.push("venue address");}
                    if budget==MissingEvidence {missing.push("ticket price");}
                    if status==ConflictingEvidence {
                        missing.push("event status");
                    }

                    if let Some(q) = self.query(&format!(
                        "{} official {}",name,missing.join(" ")
                    )) {
                        missing_queries.push(q);
                    }
                }
            }
        }

        // Improve coverage before repeatedly researching one activity.
        if candidates.len()<self.count ||
            (self.interests.len()>1 && covered.len()<2)
        {
            for interest in &self.interests {
                if !covered.contains(interest) {
                    if let Some(q) = self.query(
                        &format!("{interest} events")
                    ).filter(&unseen) {
                        return Some(q);
                    }
                }
            }
        }

        missing_queries.into_iter().find(unseen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Original request and captured evidence replay"]
    fn native_collection_planning_replay() {
        let started=std::time::Instant::now();

        let request=std::fs::read_to_string(
            "/tmp/swarm-original-collection-request.txt"
        ).unwrap();

        let plan=LocalCollectionPlan::parse(&request).unwrap();
        assert_eq!(plan.count,5);

        let home=std::path::PathBuf::from(
            std::env::var("HOME").unwrap());

        let fixture:Value=serde_json::from_slice(
            &std::fs::read(home.join(
                "swarm-autonomous-live-evidence.json"
            )).unwrap()).unwrap();

        let inventories=fixture[0]["sources"].as_array().unwrap()
            .iter().map(|s|
                crate::core::node_evidence_inventory_v1::extract(
                    s["url"].as_str().unwrap(),
                    s["raw"].as_str().unwrap(),
                    s["mime"].as_str().unwrap_or("text/html")
                )
            ).collect::<Vec<_>>();

        let refs=inventories.iter().collect::<Vec<_>>();
        let first=plan.first_query().unwrap();
        let mut seen=HashSet::from([first.to_ascii_lowercase()]);

        println!("LOCAL_PLAN={plan:?}");
        println!("FIRST_QUERY={first}");

        let mut generated=0;

        // Exercise successive query choices without sending searches.
        for _ in 0..5 {
            let Some(query)=plan.next_search(&refs,&seen) else {
                break;
            };

            assert!(seen.insert(query.to_ascii_lowercase()));
            assert!(query.chars().count()<=500);

            println!("NEXT_QUERY={query}");
            generated+=1;
        }

        assert!(generated>0);

        println!("UNIQUE_FOLLOWUP_QUERIES={generated}");
        println!("NATIVE_PLANNING_MS={}",
            started.elapsed().as_millis());
        println!("NEURAL_INFERENCE_CALLS=0");
        println!("NETWORK_SEARCH_CALLS=0");
    }
}
