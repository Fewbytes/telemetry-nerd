"""The compute halves of the tool layer (spec 1.3): the sync `run` / `summary` / `panel` methods
of each op over a request's inputs. The daemon (Rust) resolves, fetches and stores; nothing here
does I/O beyond reading the request's input files."""
