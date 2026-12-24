Make workspace `id` the active one (calls after this one act on it).

Returns counts, open threads and source status; call workspace_get for the brief.
Source statuses: connected, restored (re-attached), conflict (the name is taken by
another spec), failed (with the error), disconnected (switching to the already-active
workspace reports state only, no reconnect).
