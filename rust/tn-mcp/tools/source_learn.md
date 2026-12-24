Discover a source's metrics and learn what is cheap to know (declared metadata, naming
conventions, knowledge packs for node_exporter/Kubernetes). Slow on huge sources (it lists
every metric name); run it once per source, then use catalog_search. Returns counts,
caveats and `families`: name groups (metrics sharing a prefix, least-reviewed first;
catalog_family(family=<name>) lists one's metrics); `name_template_families` counts the
name-template families. Which services report which families: `entities`.
