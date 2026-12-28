Close panel `panel` or each of `panels` (the UI x): it leaves the page, the panel and
its data are kept. Close is not delete: panel_reopen brings it back. Each panel closes in
its own workspace (a Charts-page panel too); a `workspace` that does not hold one refuses.
All ids are checked first. Returns {closed: [ids]}.
