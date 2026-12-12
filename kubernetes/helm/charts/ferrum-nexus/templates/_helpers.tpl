{{/*
Ferrum Nexus bridge chart helpers (Ferrum Bastion, ADR-0007).
Templates fail at render time for unsafe or unbootable settings; secret values are never
rendered, only Secret references.
*/}}

{{- define "ferrum-nexus.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "ferrum-nexus.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- if contains $name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "ferrum-nexus.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "ferrum-nexus.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{- define "ferrum-nexus.imageRef" -}}
{{- $img := .image -}}
{{- $path := .path -}}
{{- $repo := $img.repository | default "" -}}
{{- if not $repo -}}
{{- fail (printf "%s.repository is required" $path) -}}
{{- end -}}
{{- if or (contains "@" $repo) (contains ":" (last (splitList "/" $repo))) -}}
{{- fail (printf "%s.repository must be a repository without tag or digest (got %s); put the digest in %s.digest" $path $repo $path) -}}
{{- end -}}
{{- if not (regexMatch "^sha256:[a-f0-9]{64}$" ($img.digest | default "")) -}}
{{- fail (printf "%s.digest is required and must be sha256:<64 hex> (images are pinned by digest only; see catalog/)" $path) -}}
{{- end -}}
{{- printf "%s@%s" $repo $img.digest -}}
{{- end -}}

{{- define "ferrum-nexus.npPeers" -}}
{{- if eq (len .ns) 0 -}}
{{- range .pods }}
- podSelector:
    {{- toYaml . | nindent 4 }}
{{- end }}
{{- else if eq (len .pods) 0 -}}
{{- range .ns }}
- namespaceSelector:
    {{- toYaml . | nindent 4 }}
{{- end }}
{{- else -}}
{{- $pods := .pods -}}
{{- range $n := .ns }}
{{- range $p := $pods }}
- namespaceSelector:
    {{- toYaml $n | nindent 4 }}
  podSelector:
    {{- toYaml $p | nindent 4 }}
{{- end }}
{{- end }}
{{- end -}}
{{- end -}}

{{- define "ferrum-nexus.selectorLabels" -}}
app.kubernetes.io/name: {{ include "ferrum-nexus.name" .root }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
{{- end -}}

{{/* Full label set: standard labels + bridge marker + commonLabels (render contract 7). */}}
{{- define "ferrum-nexus.labels" -}}
{{- $root := .root -}}
{{- $labels := dict
  "helm.sh/chart" (printf "%s-%s" $root.Chart.Name $root.Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-")
  "app.kubernetes.io/part-of" "ferrum-suite"
  "app.kubernetes.io/component" "developer-portal"
  "app.kubernetes.io/version" $root.Chart.AppVersion
  "app.kubernetes.io/managed-by" $root.Release.Service
  "bastion.ferrumedge.com/bridge-chart" $root.Chart.Name -}}
{{- $selector := include "ferrum-nexus.selectorLabels" . | fromYaml -}}
{{- range $k, $v := $root.Values.commonLabels -}}
{{- if hasKey $selector $k -}}
{{- fail (printf "commonLabels must not override the selector label %s" $k) -}}
{{- end -}}
{{- $_ := set $labels $k ($v | toString) -}}
{{- end -}}
{{- toYaml (merge $selector $labels) -}}
{{- end -}}

{{- define "ferrum-nexus.podLabels" -}}
{{- $base := include "ferrum-nexus.labels" . | fromYaml -}}
{{- $selector := include "ferrum-nexus.selectorLabels" . | fromYaml -}}
{{- range $k, $v := .root.Values.podLabels -}}
{{- if hasKey $selector $k -}}
{{- fail (printf "podLabels must not override the selector label %s" $k) -}}
{{- end -}}
{{- $_ := set $base $k ($v | toString) -}}
{{- end -}}
{{- toYaml $base -}}
{{- end -}}

{{- define "ferrum-nexus.dataClaimName" -}}
{{- .Values.persistence.existingClaim | default (printf "%s-data" (include "ferrum-nexus.fullname" .)) -}}
{{- end -}}

{{/* Validation, included once from the Deployment. */}}
{{- define "ferrum-nexus.validate" -}}
{{- $v := .Values -}}
{{- $_ := include "ferrum-nexus.imageRef" (dict "image" $v.image "path" "image") -}}
{{- if not $v.edge.adminUrl -}}
{{- fail "edge.adminUrl is required (Edge admin API URL, e.g. https://ferrum-edge-ferrum-gateway-admin.<namespace>.svc:9443)" -}}
{{- end -}}
{{- if not (regexMatch "^https?://[^/?#@]+/?$" $v.edge.adminUrl) -}}
{{- fail "edge.adminUrl must be scheme://host[:port] without path, query, fragment or credentials (FERRUM_ADMIN_URL)" -}}
{{- end -}}
{{- if and (hasPrefix "http://" $v.edge.adminUrl) (not $v.edge.allowInsecureHttp) -}}
{{- fail "edge.adminUrl uses plaintext http://, which Nexus refuses for non-loopback hosts. Use the Edge admin TLS listener (https://...:9443) or set edge.allowInsecureHttp=true (FERRUM_ADMIN_ALLOW_INSECURE_HTTP) for a disposable stack." -}}
{{- end -}}
{{- if not $v.publicUrl -}}
{{- fail "publicUrl is required (NEXUS_PUBLIC_URL, the portal's public origin; required in production)" -}}
{{- end -}}
{{- if not (regexMatch "^https?://[^/?#@]+/?$" $v.publicUrl) -}}
{{- fail "publicUrl must be an origin scheme://host[:port] (NEXUS_PUBLIC_URL)" -}}
{{- end -}}
{{- if not $v.existingSecret -}}
{{- fail "existingSecret is required (keys secret-key, admin-jwt-secret, bootstrap-token; Bastion creates ferrum-nexus-credentials)" -}}
{{- end -}}
{{- if and (ne $v.database.driver "sqlite") (not $v.database.existingSecret) -}}
{{- fail (printf "database.driver=%s requires database.existingSecret (Secret with key url; Bastion creates ferrum-nexus-db)" $v.database.driver) -}}
{{- end -}}
{{- if and $v.smtp.user (not $v.smtp.passwordSecret.name) -}}
{{- fail "smtp.user requires smtp.passwordSecret.name (NEXUS_SMTP_PASSWORD comes from a Secret)" -}}
{{- end -}}
{{- if and $v.httpRoute.enabled (eq (len $v.httpRoute.parentRefs) 0) -}}
{{- fail "httpRoute.enabled requires at least one httpRoute.parentRefs entry (your Gateway)" -}}
{{- end -}}
{{- if and $v.ingress.enabled (eq (len $v.ingress.hosts) 0) -}}
{{- fail "ingress.enabled requires at least one ingress.hosts entry" -}}
{{- end -}}
{{- $reserved := list "NODE_ENV" "NEXUS_HOST" "NEXUS_PORT" "NEXUS_PUBLIC_URL" "NEXUS_TRUSTED_PROXIES" "NEXUS_SECRET_KEY" "FERRUM_ADMIN_JWT_SECRET" "NEXUS_BOOTSTRAP_TOKEN" "NEXUS_DB_DRIVER" "NEXUS_DB_URL" "NEXUS_SQLITE_PATH" "FERRUM_ADMIN_URL" "FERRUM_ADMIN_ALLOW_INSECURE_HTTP" "FERRUM_ADMIN_CA_FILE" "FERRUM_NAMESPACE" "FERRUM_ADMIN_JWT_AUDIENCE" "FERRUM_GATEWAY_PUBLIC_URL" "NEXUS_SMTP_HOST" "NEXUS_SMTP_PORT" "NEXUS_SMTP_SECURE" "NEXUS_SMTP_USER" "NEXUS_SMTP_PASSWORD" "NEXUS_EMAIL_FROM" "NEXUS_ALLOW_PRIVATE_UPSTREAMS" "NEXUS_LOG_LEVEL" -}}
{{- range $v.extraEnv -}}
{{- if has .name $reserved -}}
{{- fail (printf "extraEnv must not set %s; it is managed by a chart value" .name) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "ferrum-nexus.httpPort" -}}8787{{- end -}}
