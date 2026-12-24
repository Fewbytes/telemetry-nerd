Run a code node's stored code again on the same inputs (e.g. after a kernel
restart or a failed run). Creates a NEW node with rerun_of=<code_node>; finished
nodes are never changed. To change the code, call run_code. Returns what run_code
returns.
