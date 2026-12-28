import { describe, expect, it } from "vitest";
import { domIdOf, objectHref, parseHash, workspaceHref } from "./route";

const W = "w_06drpx0r019n3tzw";
const P = "p_06drpx0r019n3v0g";
const G = "pg_06drpx0r019n3tzz";

describe("parseHash", () => {
  it("reads the workspace, the page and the object a link names", () => {
    expect(parseHash(`#/w/${W}`)).toEqual({ wid: W, page: "panels", target: null, legacy: null });
    expect(parseHash(`#/w/${W}/catalog`)).toEqual({ wid: W, page: "catalog", target: null, legacy: null });
    expect(parseHash(`#/w/${W}/proposals`)).toEqual({ wid: W, page: "proposals", target: null, legacy: null });
    expect(parseHash(`#/w/${W}/p/${P}`)).toEqual({ wid: W, page: "panels", target: P, legacy: null });
    expect(parseHash(`#/w/${W}/pg/${G}`).target).toBe(G);
  });
  it("marks a hash without a workspace for resolving (old links, or none)", () => {
    expect(parseHash("").legacy).toEqual({ kind: "default" });
    expect(parseHash("#/").legacy).toEqual({ kind: "default" });
    expect(parseHash("#/catalog")).toMatchObject({ wid: null, page: "catalog", legacy: { kind: "default" } });
    expect(parseHash("#/charts").legacy).toEqual({ kind: "charts", panel: null });
    expect(parseHash(`#/charts/${P}`).legacy).toEqual({ kind: "charts", panel: P });
    expect(parseHash(`#/panel/${P}`).legacy).toEqual({ kind: "object", id: P });
    expect(parseHash(`#/group/${G}`).legacy).toEqual({ kind: "object", id: G });
    expect(parseHash("#/w/not-a-workspace").wid).toBeNull();
  });
});

describe("links", () => {
  it("name their workspace, and round-trip", () => {
    expect(workspaceHref(W)).toBe(`#/w/${W}`);
    expect(workspaceHref(W, "catalog")).toBe(`#/w/${W}/catalog`);
    expect(objectHref(W, P)).toBe(`#/w/${W}/p/${P}`);
    expect(objectHref(W, G)).toBe(`#/w/${W}/pg/${G}`);
    expect(parseHash(objectHref(W, G))).toMatchObject({ wid: W, target: G });
  });
  it("find the element an object renders as", () => {
    expect(domIdOf(P)).toBe(`panel-${P}`);
    expect(domIdOf(G)).toBe(`group-${G}`);
    expect(domIdOf("f_06drpx0r019n3v0g")).toBe("finding-f_06drpx0r019n3v0g");
    expect(domIdOf("d_06drpx0r019n3v0g")).toBeNull();
  });
});
