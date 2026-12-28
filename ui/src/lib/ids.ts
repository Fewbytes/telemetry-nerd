/**
 * Object ids (design-docs/workspace-scoping.md section 4): `<kind>_<body>`, the body 16
 * characters of lowercase Crockford base32 (48 bits of creation ms, then 32 random bits), so
 * ids of one kind sort by creation time as plain strings.
 */
export const ID_PREFIXES = {
  w: "workspace", p: "panel", d: "dataset", h: "hypothesis", f: "finding", a: "annotation",
  g: "gap", t: "thread", m: "message", c: "code", pg: "group", n: "node", ls: "lesson", cp: "proposal",
} as const;

export type IdKind = (typeof ID_PREFIXES)[keyof typeof ID_PREFIXES];

export const ID_BODY = "[0-9a-hjkmnp-tv-z]{16}";
const ID = new RegExp(`^(${Object.keys(ID_PREFIXES).join("|")})_${ID_BODY}$`);

/** The kind of a well-formed id, else null. */
export function idKind(id: string): IdKind | null {
  const m = ID.exec(id);
  return m ? ID_PREFIXES[m[1] as keyof typeof ID_PREFIXES] : null;
}
