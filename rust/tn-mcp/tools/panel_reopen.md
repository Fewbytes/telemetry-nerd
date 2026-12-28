Reopen closed panel `panel` or each of `panels`: it returns to the page with its data
(undoes panel_close or the UI x). An already-open panel is left as is. Each panel
reopens in its own workspace (a Charts-page panel too). All ids are checked first; one
unknown id reopens nothing. Returns {reopened: [ids]}; closed ids are in workspace_get
`closed_panels`.
