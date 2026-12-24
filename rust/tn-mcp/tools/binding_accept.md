Confirm a `binding_suggest` suggestion by id: a catalog_bind with its roles and
join_on. `basis` (required) says what you checked. `key` names the entity to bind (as in
binding_suggest); `overrides` {role: metric|null} swaps a role for one of its listed
alternatives; confidence defaults to the suggestion's (at most 0.9). Unfilled roles raise
Gaps exactly as in catalog_bind.
