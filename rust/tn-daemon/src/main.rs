//! `telemetry-nerd`: the Rust daemon (spec section 4.1); see the tn_daemon crate docs.

fn main() -> anyhow::Result<()> {
    tn_daemon::tn_main()
}
