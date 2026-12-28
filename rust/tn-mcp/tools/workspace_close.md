Close workspace `id` when its investigation is done: it becomes read-only (every tool that
would change it refuses; reading it still works), leaves workspace_list unless
include_closed=true, and its kernel stops. Nothing is deleted: workspace_reopen undoes it.
A session working in it keeps reading it; workspace_switch or workspace_create to work
elsewhere. The Charts page cannot be closed. Returns the workspace.
