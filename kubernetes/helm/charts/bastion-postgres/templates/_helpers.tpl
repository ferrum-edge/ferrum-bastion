{{/*
bastion-postgres helpers (Ferrum Bastion). EVALUATION ONLY.
*/}}

{{- define "bastion-postgres.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "bastion-postgres.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "bastion-postgres.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{- define "bastion-postgres.imageRef" -}}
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

{{- define "bastion-postgres.npPeers" -}}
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

{{- define "bastion-postgres.selectorLabels" -}}
app.kubernetes.io/name: {{ include "bastion-postgres.name" .root }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
{{- end -}}

{{- define "bastion-postgres.podLabels" -}}
{{- $base := include "bastion-postgres.labels" . | fromYaml -}}
{{- $selector := include "bastion-postgres.selectorLabels" . | fromYaml -}}
{{- range $k, $v := .root.Values.podLabels -}}
{{- if hasKey $selector $k -}}
{{- fail (printf "podLabels must not override the selector label %s" $k) -}}
{{- end -}}
{{- $_ := set $base $k ($v | toString) -}}
{{- end -}}
{{- toYaml $base -}}
{{- end -}}

{{/* Named after the release so `ferrum-postgres` yields ferrum-postgres.<ns>.svc (render contract 3.3a). */}}
{{- define "bastion-postgres.fullname" -}}
{{- .Values.fullnameOverride | default .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "bastion-postgres.labels" -}}
{{- $root := .root -}}
{{- $labels := dict
  "helm.sh/chart" (printf "%s-%s" $root.Chart.Name $root.Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-")
  "app.kubernetes.io/part-of" "ferrum-suite"
  "app.kubernetes.io/component" "database"
  "app.kubernetes.io/version" $root.Chart.AppVersion
  "app.kubernetes.io/managed-by" $root.Release.Service
  "bastion.ferrumedge.com/bridge-chart" $root.Chart.Name
  "bastion.ferrumedge.com/evaluation-only" "true" -}}
{{- $selector := include "bastion-postgres.selectorLabels" . | fromYaml -}}
{{- range $k, $v := $root.Values.commonLabels -}}
{{- if hasKey $selector $k -}}
{{- fail (printf "commonLabels must not override the selector label %s" $k) -}}
{{- end -}}
{{- $_ := set $labels $k ($v | toString) -}}
{{- end -}}
{{- toYaml (merge $selector $labels) -}}
{{- end -}}

{{- define "bastion-postgres.validate" -}}
{{- $_ := include "bastion-postgres.imageRef" (dict "image" .Values.image "path" "image") -}}
{{- if not .Values.existingSecret -}}
{{- fail "existingSecret is required (Secret with key postgres-password; Bastion creates ferrum-postgres-credentials)" -}}
{{- end -}}
{{- end -}}
