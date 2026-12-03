use reaper_stt::{compiled_backend_name, emit_ndjson, SttProgressEvent};
use std::io;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--capabilities") {
        let out = serde_json::json!({
            "name": "reaper-stt",
            "version": env!("CARGO_PKG_VERSION"),
            "backend": compiled_backend_name(),
            "protocol": "ndjson-v1",
            "single_model_load": true,
        });
        println!("{out}");
        return;
    }
    let mut stdout = io::stdout();
    let _ = emit_ndjson(
        &mut stdout,
        &SttProgressEvent::Error {
            message: "pass --capabilities to inspect STT sidecar or run via reaper-bridge".into(),
        },
    );
}
