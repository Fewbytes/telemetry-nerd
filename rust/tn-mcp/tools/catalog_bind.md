Bind signals to the roles of a model for one service/resource `key`. kinds and roles:
littles_law {arrival_rate, latency, concurrency}; RED {rate, errors, duration};
USE {utilization, saturation, errors}. Give every role: a metric name, or null when no
such signal exists: each null raises a Gap recommending the missing instrumentation.
`join_on` lists the labels that tie the signals together. Same basis/confidence rules as
catalog_relate; origin is claude.
