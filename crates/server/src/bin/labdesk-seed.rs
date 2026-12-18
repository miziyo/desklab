//! Test tool: fill a data directory with a synthetic session of a given size.
//! Usage: labdesk-seed --data-dir DIR [--mb 66] [--cwd DIR]
//!
//! The event mix imitates real agent turns: user, thought, tool_call, tool_update (large),
//! assistant, turn_end. Sizes are pseudo-random but deterministic.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use labdesk_store::{BatchEvent, Store};
use serde_json::json;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next() as usize) % (hi - lo)
    }
}

const WORDS: &[&str] = &[
    "the", "sample", "gene", "expression", "matrix", "normalised", "cluster", "result", "plot", "figure",
    "p-value", "variance", "dataframe", "column", "row", "analysis", "notebook", "python", "import", "pandas",
    "numpy", "seurat", "cell", "batch", "effect", "검증", "결과", "데이터", "분석", "그림",
];

fn text(rng: &mut Rng, lo: usize, hi: usize) -> String {
    let bytes = rng.range(lo, hi);
    let mut s = String::with_capacity(bytes + 16);
    while s.len() < bytes {
        s.push_str(WORDS[rng.range(0, WORDS.len())]);
        s.push(if rng.range(0, 12) == 0 { '\n' } else { ' ' });
    }
    s
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut data_dir = None;
    let mut mb: usize = 66;
    let mut cwd = String::from(".");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data-dir" => data_dir = Some(PathBuf::from(args.next().context("--data-dir value")?)),
            "--mb" => mb = args.next().context("--mb value")?.parse()?,
            "--cwd" => cwd = args.next().context("--cwd value")?,
            other => bail!("unknown argument {other}"),
        }
    }
    let data_dir = data_dir.context("--data-dir is required")?;
    let store = Store::open(&data_dir.join("labdesk.db"))?;
    store.ensure_session("main", "omp", &cwd).await?;

    let target = mb * 1024 * 1024;
    let mut rng = Rng(42);
    let mut written = 0usize;
    let mut events = 0usize;
    let mut turn = 0usize;
    let started = Instant::now();
    while written < target {
        let mut batch = Vec::with_capacity(600);
        for _ in 0..100 {
            turn += 1;
            let client_id = format!("seed-{turn}");
            let mut turn_events = vec![
                ("user".to_string(), json!({ "text": text(&mut rng, 40, 600), "seedClientId": client_id })),
                ("thought".to_string(), json!({ "text": text(&mut rng, 300, 3000) })),
            ];
            for t in 0..rng.range(0, 4) {
                let id = format!("tool-{turn}-{t}");
                turn_events.push((
                    "tool_call".to_string(),
                    json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": format!("[py] step {t}"), "kind": "execute", "status": "pending",
                            "rawInput": { "code": text(&mut rng, 200, 2000) } }),
                ));
                turn_events.push((
                    "tool_update".to_string(),
                    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed",
                            "content": [{ "type": "content", "content": { "type": "text", "text": text(&mut rng, 2000, 40000) } }] }),
                ));
            }
            turn_events.push(("assistant".to_string(), json!({ "text": text(&mut rng, 200, 5000) })));
            turn_events.push(("turn_end".to_string(), json!({ "clientId": client_id, "stopReason": "end_turn" })));
            for (_, body) in &turn_events {
                written += body.to_string().len();
            }
            events += turn_events.len();
            batch.extend(turn_events);
        }
        store.append_batch("main", batch.into_iter().map(|(k, b)| BatchEvent::new(&k, b)).collect()).await?;
        eprint!("\r{} MB / {} MB, {} events", written / 1024 / 1024, mb, events);
    }
    eprintln!();
    println!(
        "seeded {} events, {:.1} MB of JSON bodies, {} turns in {:.1}s -> {}",
        events,
        written as f64 / 1024.0 / 1024.0,
        turn,
        started.elapsed().as_secs_f64(),
        store.path().display()
    );
    Ok(())
}
