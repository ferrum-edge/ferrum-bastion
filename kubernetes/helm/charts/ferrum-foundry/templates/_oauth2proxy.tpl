{{/* oauth2-proxy container, shared by the sidecar and the separate-Deployment topologies. */}}
{{- define "ferrum-foundry.oauth2ProxyContainer" -}}
{{- $root := .root -}}
{{- $o := $root.Values.oauth2Proxy -}}
- name: oauth2-proxy
  image: {{ include "ferrum-foundry.imageRef" (dict "image" $o.image "path" "oauth2Proxy.image") | quote }}
  imagePullPolicy: {{ $o.pullPolicy }}
  args:
    - --alpha-config=/etc/oauth2-proxy/alpha-config.yaml
    - --reverse-proxy=true
    - --redirect-url={{ $o.redirectUrl }}
    {{- range $o.emailDomains }}
    - --email-domain={{ . }}
    {{- end }}
    - --cookie-secure=true
    # Re-check the session with the identity provider once it is older than cookieRefresh, and
    # let the cookie lapse cookieExpire after the last refresh (values.yaml).
    - --cookie-refresh={{ include "ferrum-foundry.cookieRefresh" $root }}
    - --cookie-expire={{ include "ferrum-foundry.cookieExpire" $root }}
    - --skip-provider-button=true
    - --silence-ping-logging=true
  env:
    - name: OAUTH2_PROXY_COOKIE_SECRET
      valueFrom:
        secretKeyRef:
          name: {{ $o.existingSecret }}
          key: cookie-secret
    # Substituted into alpha-config.yaml (${FOUNDRY_OAUTH2_CLIENT_ID} / ${..._SECRET}).
    - name: FOUNDRY_OAUTH2_CLIENT_ID
      valueFrom:
        secretKeyRef:
          name: {{ $o.existingSecret }}
          key: client-id
    - name: FOUNDRY_OAUTH2_CLIENT_SECRET
      valueFrom:
        secretKeyRef:
          name: {{ $o.existingSecret }}
          key: client-secret
    # Injected as X-Ferrum-Auth-Secret toward Foundry (alpha-config fromEnv).
    - name: FERRUM_TRUSTED_PROXY_SECRET
      valueFrom:
        secretKeyRef:
          name: {{ $root.Values.auth.existingSecret }}
          key: trusted-proxy-secret
    {{- if not $o.roleClaim }}
    # Fixed identity headers (alpha-config fromEnv): plain values, not secrets.
    - name: FOUNDRY_IDENTITY_ROLE
      value: {{ $o.role | quote }}
    {{- end }}
    {{- if and (not $o.namespacesClaim) $o.namespaces }}
    - name: FOUNDRY_IDENTITY_NAMESPACES
      value: {{ $o.namespaces | quote }}
    {{- end }}
  ports:
    - name: proxy
      containerPort: {{ include "ferrum-foundry.proxyPort" $root }}
      protocol: TCP
  livenessProbe:
    httpGet:
      path: /ping
      port: proxy
    periodSeconds: 10
    failureThreshold: 3
  readinessProbe:
    httpGet:
      path: /ready
      port: proxy
    periodSeconds: 10
    failureThreshold: 3
  resources:
    {{- toYaml $o.resources | nindent 4 }}
  securityContext:
    {{- toYaml $root.Values.securityContext | nindent 4 }}
  volumeMounts:
    - name: oauth2-proxy-config
      mountPath: /etc/oauth2-proxy
      readOnly: true
{{- end -}}
