// Share the CLI lifecycle and request implementation without a second engine.
#[allow(dead_code)]
#[path = "lorengine.rs"]
mod cli;
fn main() {
    cli::tui_main();
}
