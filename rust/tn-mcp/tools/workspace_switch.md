Work in workspace `id` from now on: this session only (other sessions and the user's
browser keep theirs). A call already running finishes where it started.

Returns counts, open threads and source status; call workspace_get for the brief.
Source statuses: connected, restored (re-attached), conflict (the name is taken by
another spec), failed (with the error), disconnected (switching to the workspace this
session already works in reports state only, no reconnect). Refused for the Charts page
and a closed workspace (workspace_reopen it first).
