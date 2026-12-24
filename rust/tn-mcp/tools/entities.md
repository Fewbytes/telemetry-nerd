Which services exist? (or instances, namespaces, nodes): the values of the
identifying labels (kind=service: service_name, service, app, k8s_deployment_name, job,
...; instance: service_instance_id, instance, pod, host; namespace; node) in series with
samples in the `window` (a time range) before `end`, from the source's label index (cheap: no samples
read; cached a minute). Per entity: the metric families and metrics it reports,
`active_recent` (samples in the last `recent`), and the binding_suggest ids whose metrics
it reports (`next`: binding_suggest(kind="RED", key=<entity>)). `metric` narrows to the
entities one metric reports; `label` searches one label of your choosing. `coverage`
says which labels were searched and which are absent: run this before saying a service
does not exist, and cite it; an entity not listed is "not found under these labels in
this time range", never "absent".
