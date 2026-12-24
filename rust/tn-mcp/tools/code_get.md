Read a code node's stored text, one bounded page at a time: the full code, stdout,
stderr or traceback that run_code only returns shortened. part: all (labelled sections)
| stdout | stderr | traceback | code. offset/limit in characters (limit at most 20000);
follow next_offset while it is not null. Text only, never dataset rows: use `show` or
`query` for data. Returns {code_node, part, status, offset, total_chars, text,
next_offset, note?}.
