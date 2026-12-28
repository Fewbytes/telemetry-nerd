/**
 * The URL owns the workspace a tab shows (design-docs/workspace-scoping.md section 8):
 * `#/w/<wid>` its panels, `#/w/<wid>/catalog` and `#/w/<wid>/proposals` the other pages,
 * `#/w/<wid>/<kind>/<id>` one object on its board (the links the daemon and the agent hand out:
 * `#/w/w_…/p/p_…`). Nothing on the daemon says what a tab shows; two tabs show two workspaces.
 *
 * A hash without a workspace (an old bookmark: `#/panel/p_…`, `#/charts`, `#/catalog`, or none)
 * is resolved once to one with a workspace and replaced (`legacy`).
 */

export type Page = "panels" | "catalog" | "proposals";

export interface Route {
  /** the workspace the tab shows; null: resolve `legacy` first */
  wid: string | null;
  page: Page;
  /** the object the link points at (scrolled to on the board) */
  target: string | null;
  /** what a hash without a workspace asked for: the Charts page, one object, or the default */
  legacy: null | { kind: "charts"; panel: string | null } | { kind: "object"; id: string } | { kind: "default" };
}

const WID = /^w_[0-9a-z]+$/;
const OBJ = /^[a-z]+_[0-9a-z]+$/;

export function parseHash(hash: string): Route {
  const h = hash.replace(/^#\/?/, "");
  const parts = h.split("?", 1)[0].split("/").filter((s) => s !== "");
  if (parts[0] === "w" && parts[1] && WID.test(parts[1])) {
    const wid = parts[1];
    const rest = parts.slice(2);
    if (rest[0] === "catalog") return { wid, page: "catalog", target: null, legacy: null };
    if (rest[0] === "proposals") return { wid, page: "proposals", target: null, legacy: null };
    if (rest.length >= 2 && OBJ.test(rest[1])) return { wid, page: "panels", target: rest[1], legacy: null };
    return { wid, page: "panels", target: null, legacy: null };
  }
  const page: Page = parts[0] === "catalog" ? "catalog" : parts[0] === "proposals" ? "proposals" : "panels";
  if (parts[0] === "charts") {
    const panel = parts[1] && OBJ.test(parts[1]) ? parts[1] : null;
    return { wid: null, page, target: panel, legacy: { kind: "charts", panel } };
  }
  if (parts.length >= 2 && OBJ.test(parts[1])) {
    return { wid: null, page, target: parts[1], legacy: { kind: "object", id: parts[1] } };
  }
  return { wid: null, page, target: null, legacy: { kind: "default" } };
}

/** `#/w/<wid>` (the panels), or one of its pages. */
export const workspaceHref = (wid: string, page: Page = "panels"): string =>
  page === "panels" ? `#/w/${wid}` : `#/w/${wid}/${page}`;

/** The id's kind prefix (`p` of `p_…`, `pg` of `pg_…`). */
const prefix = (id: string): string => id.split("_", 1)[0];

/** `#/w/<wid>/<kind>/<id>`: the object on its workspace's board (what the daemon links to). */
export const objectHref = (wid: string, id: string): string => `#/w/${wid}/${prefix(id)}/${id}`;

const DOM: Record<string, string> = {
  p: "panel", pg: "group", f: "finding", h: "hypothesis", a: "annotation", g: "gap", t: "thread", c: "code",
};

/** The element id an object renders as on the board (`panel-p_…`), null for kinds that have none. */
export const domIdOf = (id: string): string | null => {
  const kind = DOM[prefix(id)];
  return kind ? `${kind}-${id}` : null;
};
