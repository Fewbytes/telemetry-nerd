Switch reference layers on a time-series panel; only the flags you pass change.
normal: seasonal normal band (the same hour of the week, from the operating profile);
limit: the physical limit line (a bounded_by metric, e.g. filesystem size);
ghost: the same time range last week as a faint dashed line (fetches it, so off by default).
limit defaults to on where the data exists. normal is a compute feature (model output):
off unless opted in (here, or show(compute=["normal"])); switching it on computes the
profile, and with no compute server attached it fails with compute_unavailable. The UI
says why a layer is unavailable.
