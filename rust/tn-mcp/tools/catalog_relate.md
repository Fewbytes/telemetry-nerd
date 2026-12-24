Record typed edges between metrics (level=catalog) or datasets (level=workspace), up to
200 per call. Each claim: {subject, kind, object, confidence, basis, params?, retract?}.
kinds: derived_from, part_of (errors part_of requests), same_quantity, upstream_of,
bounded_by (subject never exceeds object at the same labels: avail bounded_by size),
threshold_by (the object is a known threshold line for the subject: critical temperature,
request; params tone bad|warn|info),
bounded_by/threshold_by take params join_on (labels shared), matchers ({"resource": "memory"}),
applies_to ("rate" bounds rate(subject)), zero_is_unlimited, expr (derived target such as
"quota / period"), label,
correlated (needs params {coefficient, lag_ms, scope}; evidence, capped at 0.7).
`basis` is required; confidence at most 0.9. Set retract=true to say an edge does not hold
(it removes a wrong pack edge without erasing history). Origin is always claude: user
claims outrank you, and the result says whether each claim is now the winner.
