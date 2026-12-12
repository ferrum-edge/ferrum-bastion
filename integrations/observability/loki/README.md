# Logs: Loki with promtail or Grafana Alloy (the agent)

Ferrum Edge writes runtime events as one JSON object per line to stdout/stderr (fields `timestamp`,
`level`, `fields.message`, `target`; observed from the `ferrumedge/ferrum-edge:v1.0.1` image), and
the `stdout_logging` plugin writes one JSON transaction summary per line to stdout
(ferrum-edge v1.0.1 `docs/plugins.md:675`). Ferrum Alloy services log JSON by default
(ferrum-alloy v1.0.0 `docs/configuration.md:289-322`). Bastion adds no log shipper: collect container
stdout with the agent you already run.

Access logs exist only while a `stdout_logging` plugin is configured. Like every plugin it is gateway
configuration owned by the customer or GitForgeOps, not Bastion (ADR-0005). Edge also has a
`loki_logging` plugin that pushes directly to Loki (`docs/plugins.md:1604`); that is the same kind of
gateway configuration.

Minimal promtail stage for Kubernetes pods (adapt the selector to your labels):

```yaml
scrape_configs:
  - job_name: ferrum-edge
    kubernetes_sd_configs:
      - role: pod
    relabel_configs:
      - source_labels: [__meta_kubernetes_pod_label_app_kubernetes_io_name]
        regex: ferrum-gateway
        action: keep
    pipeline_stages:
      - cri: {}
      - json:
          expressions:
            level: level
            target: target
      - labels:
          level:
```

Keep labels low-cardinality (level, target); never promote request paths, consumer names or client
addresses to labels. Grafana Alloy (the agent, not Ferrum Alloy) uses the equivalent
`loki.process` with `stage.json` and `stage.labels`.

Edge redacts credential-class metadata before serialization and never logs request or response bodies
(`docs/configuration.md:87-88`, `docs/log_schema.md`); do not add pipeline stages that re-parse
request headers into labels.
