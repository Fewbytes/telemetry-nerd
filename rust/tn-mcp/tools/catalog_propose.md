End-of-session (/telemetry-nerd:wrap): PROPOSE catalog updates for the user to
approve in the UI, up to 50 per call. Each: {metric, field, value, confidence, basis,
evidence?} with the fields and values of catalog_write; evidence: finding/panel ids
(f_…, p_…) the value rests on. Nothing reaches the catalog until the user approves
(then a claim origin=claude verified_by=user; an edited value is the user's own claim).
Use catalog_write instead for what you need now, mid-investigation. Items are checked
one by one: unknown metric, bad value, duplicate of an open proposal, already confirmed
by the user. Returns {results: [{metric, field, status: proposed|rejected,
proposal?, reason?}]}.
