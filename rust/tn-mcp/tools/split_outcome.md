Latency by outcome: for a histogram-backed dataset (latency distribution or
histogram_quantile series) open TWO new panels, successful and failed requests, so fast errors
cannot flatter the latency and slow errors cannot hide in it. The outcome label (status,
code, outcome, result, ...) and its values are found and classified deterministically: HTTP
2xx/3xx success, 5xx failure; 4xx and unknown values are left out and listed in `excluded`.
Use it whenever you report latency for a service that returns errors, and say which label
and values were used. Returns {label, success: {panel, dataset, values}, failure, excluded}.
