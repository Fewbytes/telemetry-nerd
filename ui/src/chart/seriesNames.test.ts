import { describe, expect, it } from "vitest";
import { seriesLabels, shortNamer } from "./seriesNames";

describe("seriesLabels", () => {
  it("drops constant labels and shows the lone varying value", () => {
    expect(seriesLabels([{ job: "x", i: "a" }, { job: "x", i: "b" }])).toEqual(["a", "b"]);
  });
  it("drops a shared __name__ but keeps a varying one", () => {
    expect(seriesLabels([{ __name__: "m", i: "a" }, { __name__: "m", i: "b" }])).toEqual(["a", "b"]);
    expect(seriesLabels([{ __name__: "m1" }, { __name__: "m2" }])).toEqual(["m1", "m2"]);
    expect(seriesLabels([{ __name__: "m1", i: "a" }, { __name__: "m2", i: "a" }, { __name__: "m2", i: "b" }])).toEqual(["m1 · i=a", "m2 · i=a", "m2 · i=b"]);
  });
  it("joins several varying keys sorted by key", () => {
    expect(seriesLabels([{ z: "1", a: "x" }, { z: "2", a: "y" }])).toEqual(["x", "y"]);
  });
  it("single series: name, then full list, then total", () => {
    expect(seriesLabels([{ __name__: "m", i: "a" }])).toEqual(["m"]);
    expect(seriesLabels([{ i: "a", j: "b" }])).toEqual(["total"]);
    expect(seriesLabels([{}])).toEqual(["total"]);
  });
  it("disambiguates identical short names", () => {
    expect(seriesLabels([{ i: "a" }, { i: "a" }, { i: "a" }])).toEqual(["i=a", "i=a #2", "i=a #3"]);
    expect(seriesLabels([{ i: "a", j: "1" }, { i: "b", j: "1" }, { i: "b", j: "1" }])).toEqual(["a", "b", "b #2"]);
    // a literal "a #2" cannot collide with a generated suffix
    expect(seriesLabels([{ i: "a" }, { i: "a" }, { i: "a #2" }])).toEqual(["a", "a #3", "a #2"]);
  });
  it("renders a missing key as an em dash", () => {
    expect(seriesLabels([{ i: "a" }, {}])).toEqual(["a", "—"]);
    expect(seriesLabels([{ i: "a", j: "1" }, { j: "2" }])).toEqual(["a", "—"]);
  });
  it("names a lone Home Assistant series by its friendly_name, not the label set", () => {
    const ha = { domain: "sensor", entity: "sensor.alpstuga_co2", friendly_name: "Bedroom climate monitor Carbon dioxide", host: "domovoy", instance: "h:9", job: "ha" };
    expect(seriesLabels([ha])).toEqual(["Bedroom climate monitor Carbon dioxide"]);
  });
  it("names a lone series without a human label by its metric, else 'total'", () => {
    expect(seriesLabels([{ __name__: "co2_ppm", job: "ha", host: "h" }])).toEqual(["co2_ppm"]);
    expect(seriesLabels([{ job: "ha", host: "h" }])).toEqual(["total"]);
  });
  it("shows the one label that separates pods, bare, ignoring constant infrastructure labels", () => {
    const pod = (p: string, instance: string) => ({ job: "api", service: "api", pod: p, instance });
    expect(seriesLabels([pod("api-1", "10.0.0.1:80"), pod("api-2", "10.0.0.2:80")])).toEqual(["api-1", "api-2"]);
  });
  it("prefers identity labels over infrastructure ones when either would separate", () => {
    const all = [{ job: "a", host: "h1", friendly_name: "Kitchen" }, { job: "b", host: "h2", friendly_name: "Bedroom" }];
    expect(seriesLabels(all)).toEqual(["Kitchen", "Bedroom"]);
    expect(seriesLabels([{ job: "a", pod: "p1" }, { job: "b", pod: "p2" }])).toEqual(["p1", "p2"]);
  });
  it("combines labels as k=v only when no single label separates the series", () => {
    const all = [{ pod: "p1", job: "a" }, { pod: "p1", job: "b" }, { pod: "p2", job: "a" }];
    expect(seriesLabels(all)).toEqual(["pod=p1, job=a", "pod=p1, job=b", "pod=p2, job=a"]);
  });
  it("disambiguates identical human labels with #n", () => {
    expect(seriesLabels([{ friendly_name: "Hall" }, { friendly_name: "Hall" }])).toEqual(["Hall", "Hall #2"]);
  });
  it("does not depend on input order", () => {
    const all = [{ b: "1", a: "2" }, { b: "2", a: "3" }, { b: "3", a: "2" }];
    const pick = (ls: Record<string, string>[]) => { const n = shortNamer(ls); return all.map((l) => n(l)); };
    expect(pick([...all].reverse())).toEqual(pick(all));
    expect(pick([all[1], all[2], all[0]])).toEqual(pick(all));
  });
});

describe("shortNamer", () => {
  it("looks up by labels and falls back to the full selector", () => {
    const n = shortNamer([{ i: "a" }, { i: "b" }]);
    expect(n({ i: "b" })).toBe("b");
    expect(n({ i: "zzz" })).toBe('{i="zzz"}');
  });
});
