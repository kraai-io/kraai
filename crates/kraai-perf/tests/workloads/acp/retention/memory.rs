use std::time::Duration;

use color_eyre::eyre::{OptionExt, Result};
use serde::Serialize;
use serde_json::{Value, json};

use super::Agent;
use crate::fixtures::resources;

pub(super) fn pid(agent: &Agent) -> Result<u32> {
    agent.child.id().ok_or_eyre("ACP process exited")
}

#[derive(Serialize)]
pub(super) struct Processes {
    pub(super) server: u32,
    pub(super) survivor: u32,
    pub(super) peers: Vec<u32>,
}

#[derive(Default, Serialize)]
pub(super) struct Sample {
    pub(super) server: Value,
    pub(super) survivor: Value,
    peers: Vec<Value>,
}

impl Processes {
    pub(super) fn sample(&self) -> Result<Sample> {
        let client = |&pid| resources(pid, std::process::id());
        Ok(Sample {
            server: resources(self.server, self.survivor)?,
            survivor: client(&self.survivor)?,
            peers: self.peers.iter().map(client).collect::<Result<_>>()?,
        })
    }

    pub(super) async fn active(
        &self,
        load: impl Future<Output = Result<()>> + Send,
    ) -> Result<Value> {
        let mut peak = Sample::default();
        let mut samples = 0;
        let mut timer = tokio::time::interval(Duration::from_millis(25));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::pin!(load);
        loop {
            let finished = tokio::select! {
                result = &mut load => {
                    result?;
                    true
                }
                _ = timer.tick() => false,
            };
            peak.update(self.sample()?);
            samples += 1;
            if finished {
                return Ok(json!({"samples":samples, "peak_by_rss":peak}));
            }
        }
    }
}

impl Sample {
    fn update(&mut self, sample: Self) {
        fn higher(peak: &mut Value, next: Value) {
            if next["rss_kib"].as_u64() > peak["rss_kib"].as_u64() {
                *peak = next;
            }
        }
        higher(&mut self.server, sample.server);
        higher(&mut self.survivor, sample.survivor);
        self.peers.resize(sample.peers.len(), Value::Null);
        for (peak, next) in self.peers.iter_mut().zip(sample.peers) {
            higher(peak, next);
        }
    }
}

pub(super) fn trends(settled: &[Sample]) -> Result<Value> {
    Ok(json!({
        "server": trend(settled.iter().map(|sample| &sample.server))?,
        "survivor": trend(settled.iter().map(|sample| &sample.survivor))?,
    }))
}

fn trend<'a>(samples: impl Iterator<Item = &'a Value>) -> Result<Value> {
    let samples: Vec<_> = samples.collect();
    let metric = if samples
        .iter()
        .all(|sample| sample["private_kib"].is_number())
    {
        "private_kib"
    } else {
        "rss_kib"
    };
    let values = samples
        .iter()
        .map(|sample| sample[metric].as_i64().ok_or_eyre("Missing memory sample"))
        .collect::<Result<Vec<_>>>()?;
    let [initial, warm, rest @ ..] = values.as_slice() else {
        return Ok(Value::Null);
    };
    let mut medians = Vec::new();
    for mut window in rest.as_chunks::<3>().0.iter().copied() {
        window.sort_unstable();
        medians.push(window[1]);
    }
    const TOLERANCE_KIB: i64 = 1024;
    let pattern = match medians.as_slice() {
        [.., early, middle, late]
            if middle - early > TOLERANCE_KIB && late - middle > TOLERANCE_KIB =>
        {
            "persistent_growth"
        }
        [.., _, middle, late] if (late - middle).abs() <= TOLERANCE_KIB => "plateau",
        [.., _, _, _] => "mixed",
        _ => "short_run",
    };
    Ok(json!({
        "metric":metric, "pattern":pattern, "tolerance_kib":TOLERANCE_KIB,
        "three_batch_medians_kib":medians,
        "warmup_delta_kib":warm - initial,
        "after_warmup_delta_kib":values.last().ok_or_eyre("No samples")? - warm,
    }))
}
