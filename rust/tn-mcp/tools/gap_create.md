Record a signal you need but cannot query (so the user can instrument it). Example:
gap_create(missing_signal="queue depth of the payments worker",
needed_for="saturation of the payments service",
suggestion={"name": "payments_queue_depth", "type": "gauge", "labels": ["worker"]}).
suggestion.type is counter|gauge|histogram|summary; labels is optional. suggestion is
optional too: leave it out when no metric can be named (missing history, a service
that emits nothing); never invent one. Forgiving: a string suggestion
("payments_queue_depth gauge") is parsed, `description` fills a missing
missing_signal/needed_for. Returns {gap}.
