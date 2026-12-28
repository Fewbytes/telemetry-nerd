Tier-2: run Python in the workspace's persistent Python kernel, for questions no
tier-1 tool answers (custom statistics, bootstrap CIs, models). Try query/analyze/
spectrum/fleet/fraction_over/... first.

inputs: the dataset handles the code reads, declared up front (e.g. ["d_…", "d_…"], as tools returned them);
they are exported before the run, the code cannot query sources. Not percentile
datasets (query the histogram). timeout_s: wall clock (default 120 s); a timeout or
crash fails the node and may restart the kernel (variables are lost, datasets kept).
In the code (tn, pl = polars and np = numpy are already bound; importing is fine):
    import telemetry_nerd.tn as tn
    df = tn.dataset("d_…")  # polars: ts_ms, series_id, avg, min, max, count
    tn.meta("d_…")         # unit, step_ms, representation, caveats, ...
    tn.put(out, like="d_…", uncertainty={"method": "bootstrap", "level": 0.95})
      # out has lo/hi columns; or exact=True for exact counts. Without either the
      # output is tagged no_uncertainty: citable, flagged 'uncertainty unknown'.
      # Inputs with lo/hi: carry their error in and add "propagation": "<how>" to
      # uncertainty, else the output is uncertainty_not_propagated (a lower bound).
    tn.put_fit("linear", {"slope": {"value": b, "interval": [lo, hi]}},
               method="OLS", diagnostics={...})
    t = tn.table("accidents")  # an imported table (table_import), by name or handle
    tn.put_table(agg, key=["road_type"], exact=["n"], intervals={"share": ["lo", "hi"]},
                 uncertainty={"method": "Wilson score", "level": 0.95})
      # a result that is not a time series: citable cell by cell (params.row)
Each run is a code node (c_…) with lineage to its inputs and outputs.
Returns {code_node, status (ok|failed), exec_status, duration_s, stdout (short),
result, outputs: [{dataset, name, representation, rows, unit, uncertainty,
uncertainty_status?, caveats, series summary or fit params}], issues (outputs not ingested),
error + traceback on failure, restarted + note when kernel state was lost}. Never
bulk data: print small aggregates only; `show` an output to draw it.
