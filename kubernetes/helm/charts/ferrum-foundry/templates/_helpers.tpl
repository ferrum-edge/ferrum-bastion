{{/*
Ferrum Foundry bridge chart helpers (Ferrum Bastion, ADR-0007).
Templates fail at render time for unsafe or unbootable settings instead of shipping a pod
that crash-loops; secret values are never rendered, only Secret references.
*/}}

{{- define "ferrum-foundry.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "ferrum-foundry.fullname" -}}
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

{{- define "ferrum-foundry.proxyName" -}}
{{- printf "%s-oauth2-proxy" (include "ferrum-foundry.fullname" . | trunc 50 | trimSuffix "-") -}}
{{- end -}}

{{- define "ferrum-foundry.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "ferrum-foundry.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{/* Selector labels. `component` distinguishes the optional oauth2-proxy Deployment. */}}
{{- define "ferrum-foundry.selectorLabels" -}}
{{- $root := .root -}}
{{- $name := include "ferrum-foundry.name" $root -}}
{{- if eq (.component | default "") "identity-proxy" -}}
{{- $name = printf "%s-oauth2-proxy" ($name | trunc 50 | trimSuffix "-") -}}
{{- end -}}
app.kubernetes.io/name: {{ $name }}
app.kubernetes.io/instance: {{ $root.Release.Name }}
{{- end -}}

{{/* Full label set: standard labels + bridge marker + commonLabels (render contract 7). */}}
{{- define "ferrum-foundry.labels" -}}
{{- $root := .root -}}
{{- $component := .component | default "admin-ui" -}}
{{- $labels := dict
  "helm.sh/chart" (printf "%s-%s" $root.Chart.Name $root.Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-")
  "app.kubernetes.io/part-of" "ferrum-suite"
  "app.kubernetes.io/component" $component
  "app.kubernetes.io/version" $root.Chart.AppVersion
  "app.kubernetes.io/managed-by" $root.Release.Service
  "bastion.ferrumedge.com/bridge-chart" $root.Chart.Name -}}
{{- $selector := include "ferrum-foundry.selectorLabels" . | fromYaml -}}
{{- range $k, $v := $root.Values.commonLabels -}}
{{- if hasKey $selector $k -}}
{{- fail (printf "commonLabels must not override the selector label %s" $k) -}}
{{- end -}}
{{- $_ := set $labels $k ($v | toString) -}}
{{- end -}}
{{- toYaml (merge $selector $labels) -}}
{{- end -}}

{{/* Pod template labels: full labels + podLabels. */}}
{{- define "ferrum-foundry.podLabels" -}}
{{- $base := include "ferrum-foundry.labels" . | fromYaml -}}
{{- $selector := include "ferrum-foundry.selectorLabels" . | fromYaml -}}
{{- range $k, $v := .root.Values.podLabels -}}
{{- if hasKey $selector $k -}}
{{- fail (printf "podLabels must not override the selector label %s" $k) -}}
{{- end -}}
{{- $_ := set $base $k ($v | toString) -}}
{{- end -}}
{{- toYaml $base -}}
{{- end -}}

{{/* Digest-only image reference: <repository>@sha256:<64 hex>. Fails when the digest is empty. */}}
{{- define "ferrum-foundry.imageRef" -}}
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

{{- define "ferrum-foundry.oauth2ProxyEnabled" -}}
{{- if .Values.oauth2Proxy.enabled -}}true{{- end -}}
{{- end -}}

{{- define "ferrum-foundry.sidecar" -}}
{{- if and .Values.oauth2Proxy.enabled (eq .Values.oauth2Proxy.topology "sidecar") -}}true{{- end -}}
{{- end -}}

{{- define "ferrum-foundry.proxyDeployment" -}}
{{- if and .Values.oauth2Proxy.enabled (eq .Values.oauth2Proxy.topology "deployment") -}}true{{- end -}}
{{- end -}}

{{/* Validation, included once from the Deployment. */}}
{{- define "ferrum-foundry.validate" -}}
{{- $v := .Values -}}
{{- $_ := include "ferrum-foundry.imageRef" (dict "image" $v.image "path" "image") -}}
{{- if not $v.edge.adminUrl -}}
{{- fail "edge.adminUrl is required (Edge admin API origin, e.g. https://ferrum-edge-ferrum-gateway-admin.<namespace>.svc:9443)" -}}
{{- end -}}
{{- if not (regexMatch "^https?://[^/?#@]+$" $v.edge.adminUrl) -}}
{{- fail "edge.adminUrl must be an origin (scheme://host[:port]) with no path, query, fragment or credentials (FERRUM_ADMIN_URL)" -}}
{{- end -}}
{{- if and (hasPrefix "http://" $v.edge.adminUrl) (not $v.edge.allowInsecureHttp) -}}
{{- fail "edge.adminUrl uses plaintext http://, which Foundry refuses in production (every request carries a signed admin JWT). Use the Edge admin TLS listener (https://...:9443) or set edge.allowInsecureHttp=true for a disposable stack." -}}
{{- end -}}
{{- if not $v.auth.existingSecret -}}
{{- fail "auth.existingSecret is required (Secret with jwt-secret and trusted-proxy-secret or bff-auth-token; Bastion creates ferrum-foundry-credentials)" -}}
{{- end -}}
{{- if eq $v.auth.mode "static" -}}
{{- if not $v.auth.allowInsecureStatic -}}
{{- fail "auth.mode=static is refused: Foundry disables static authentication in production. Use auth.mode=trusted-proxy behind an identity-aware proxy, or set auth.allowInsecureStatic=true for a disposable development stack." -}}
{{- end -}}
{{- if gt (int $v.replicaCount) 1 -}}
{{- fail "auth.mode=static keeps sessions in process memory and is single-replica (ferrum-foundry docs/deployment.md); set replicaCount=1" -}}
{{- end -}}
{{- if not $v.edge.jwtNamespaces -}}
{{- fail "auth.mode=static requires edge.jwtNamespaces (FERRUM_JWT_NAMESPACES: namespace list, or \"*\")" -}}
{{- end -}}
{{- if $v.oauth2Proxy.enabled -}}
{{- fail "oauth2Proxy.enabled requires auth.mode=trusted-proxy" -}}
{{- end -}}
{{- end -}}
{{- if $v.oauth2Proxy.enabled -}}
{{- $_ := include "ferrum-foundry.imageRef" (dict "image" $v.oauth2Proxy.image "path" "oauth2Proxy.image") -}}
{{- if not $v.oauth2Proxy.existingSecret -}}
{{- fail "oauth2Proxy.existingSecret is required (keys client-id, client-secret, cookie-secret; Bastion creates ferrum-foundry-oauth2-proxy)" -}}
{{- end -}}
{{- if not (hasPrefix "https://" $v.oauth2Proxy.issuerUrl) -}}
{{- fail "oauth2Proxy.issuerUrl must be an https:// OIDC issuer URL" -}}
{{- end -}}
{{- if not (regexMatch "^https://.+/oauth2/callback$" $v.oauth2Proxy.redirectUrl) -}}
{{- fail "oauth2Proxy.redirectUrl must be https://<public host>/oauth2/callback" -}}
{{- end -}}
{{- if eq (len $v.oauth2Proxy.emailDomains) 0 -}}
{{- fail "oauth2Proxy.emailDomains must list at least one domain (use \"*\" to accept any authenticated user)" -}}
{{- end -}}
{{- if and (ne $v.oauth2Proxy.role "admin") (not $v.oauth2Proxy.roleClaim) (not $v.oauth2Proxy.namespaces) (not $v.oauth2Proxy.namespacesClaim) -}}
{{- fail "oauth2Proxy.namespaces or oauth2Proxy.namespacesClaim is required for a non-admin role (Foundry requires X-Ferrum-Namespaces for viewer/operator)" -}}
{{- end -}}
{{- $refresh := include "ferrum-foundry.cookieRefresh" . -}}
{{- $expire := include "ferrum-foundry.cookieExpire" . -}}
{{- if ge (include "ferrum-foundry.durationSeconds" $refresh | int) (include "ferrum-foundry.durationSeconds" $expire | int) -}}
{{- fail (printf "oauth2Proxy.cookieRefresh (%s) must be shorter than oauth2Proxy.cookieExpire (%s)" $refresh $expire) -}}
{{- end -}}
{{- end -}}
{{- if le (int $v.terminationGracePeriodSeconds) (div (int $v.shutdownTimeoutMs) 1000) -}}
{{- fail (printf "terminationGracePeriodSeconds (%d) must exceed FERRUM_SHUTDOWN_TIMEOUT (%dms) so Foundry finishes its drain before SIGKILL" (int $v.terminationGracePeriodSeconds) (int $v.shutdownTimeoutMs)) -}}
{{- end -}}
{{- if and (or $v.ingress.enabled $v.httpRoute.enabled) (eq $v.auth.mode "trusted-proxy") (not $v.oauth2Proxy.enabled) (not $v.externalIdentityProxy) -}}
{{- fail "Refusing to expose Foundry through Ingress/HTTPRoute without an identity-aware proxy: enable oauth2Proxy, or set externalIdentityProxy=true when your ingress layer strips and injects the X-Ferrum-Auth-Secret / X-Forwarded-User / X-Ferrum-Role / X-Ferrum-Namespaces headers" -}}
{{- end -}}
{{- if and $v.httpRoute.enabled (eq (len $v.httpRoute.parentRefs) 0) -}}
{{- fail "httpRoute.enabled requires at least one httpRoute.parentRefs entry (your Gateway)" -}}
{{- end -}}
{{- if and $v.ingress.enabled (eq (len $v.ingress.hosts) 0) -}}
{{- fail "ingress.enabled requires at least one ingress.hosts entry" -}}
{{- end -}}
{{- $reserved := list "NODE_ENV" "PORT" "FERRUM_BIND_ADDRESS" "FERRUM_ADMIN_URL" "FERRUM_ALLOW_INSECURE_ADMIN_HTTP" "FERRUM_TLS_CA_PATH" "FERRUM_TLS_CA_ROOT" "FERRUM_JWT_SECRET" "FERRUM_JWT_AUDIENCE" "FERRUM_JWT_NAMESPACES" "FERRUM_AUTH_MODE" "FERRUM_ALLOW_INSECURE_STATIC_AUTH" "FERRUM_TRUSTED_PROXY_SECRET" "FERRUM_BFF_AUTH_TOKEN" "FERRUM_AUTH_LOGIN_URL" "FERRUM_AUTH_LOGOUT_URL" "FERRUM_SHUTDOWN_TIMEOUT" -}}
{{- range $v.extraEnv -}}
{{- if has .name $reserved -}}
{{- fail (printf "extraEnv must not set %s; it is managed by a chart value" .name) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* Name/port of the Service that should receive user traffic (Ingress / HTTPRoute). */}}
{{/* oauth2-proxy session settings. The defaults repeat values.yaml for releases upgraded with
`--reuse-values`, which keeps the previous chart's defaults (without these keys). */}}
{{- define "ferrum-foundry.cookieRefresh" -}}{{ .Values.oauth2Proxy.cookieRefresh | default "1m" }}{{- end -}}
{{- define "ferrum-foundry.cookieExpire" -}}{{ .Values.oauth2Proxy.cookieExpire | default "8h" }}{{- end -}}

{{/* Seconds in a duration of the form <positive integer><s|m|h> (values.schema.json enforces it). */}}
{{- define "ferrum-foundry.durationSeconds" -}}
{{- $m := regexFind "^[1-9][0-9]*" . | int -}}
{{- $unit := trimPrefix (regexFind "^[0-9]+" .) . -}}
{{- if eq $unit "h" -}}{{ mul $m 3600 }}{{- else if eq $unit "m" -}}{{ mul $m 60 }}{{- else if eq $unit "s" -}}{{ $m }}{{- else -}}
{{- fail (printf "%q is not a duration of the form <positive integer><s|m|h>" .) -}}
{{- end -}}
{{- end -}}

{{- define "ferrum-foundry.entryService" -}}
{{- if include "ferrum-foundry.proxyDeployment" . -}}
{{- include "ferrum-foundry.proxyName" . -}}
{{- else -}}
{{- include "ferrum-foundry.fullname" . -}}
{{- end -}}
{{- end -}}

{{/* Foundry container port and oauth2-proxy port (fixed; image sets PORT=8080). */}}
{{- define "ferrum-foundry.httpPort" -}}8080{{- end -}}
{{- define "ferrum-foundry.proxyPort" -}}4180{{- end -}}

{{/* NetworkPolicy peers: namespace selectors and pod selectors; when both are given every
     namespace selector is paired with every pod selector (same as upstream ferrum-gateway). */}}
{{- define "ferrum-foundry.npPeers" -}}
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
