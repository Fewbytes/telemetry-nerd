Close panel group `group` (a model view or metric set) and every panel in it, like the
UI x on the group. Close is not delete: the group and panels are kept (group_reopen
brings them back). Returns {closed: group, closed_panels: [ids]}.
