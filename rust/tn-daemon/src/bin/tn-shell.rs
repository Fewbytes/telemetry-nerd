//! `tn-shell`: the legacy front (prototype, bead 69ix.9); see the tn_daemon crate docs.

fn main() -> anyhow::Result<()> {
    tn_daemon::shell_main()
}
