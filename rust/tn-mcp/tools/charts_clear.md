Close every open panel and group on the Charts page (the ad-hoc page, never an
investigation). Close is not delete: everything is kept (panel_reopen / group_reopen
bring it back). Returns
{panels_closed, groups_closed}. `workspace` is only a guard: naming an investigation is
refused, because its panels are evidence and are never bulk-closed.
