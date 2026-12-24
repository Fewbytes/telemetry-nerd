Reopen closed panel group `group` and every panel in it (undoes group_close or the UI x
on the group). An already-open group is left as is. Returns {reopened: group,
reopened_panels: [ids]}; closed groups are marked `closed` in workspace_get `groups`.
