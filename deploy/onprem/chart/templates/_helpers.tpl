{{- define "rx.security" -}}
{allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: {drop: ["ALL"]}}
{{- end }}
{{- define "rx.image" -}}
{{- $image := required "a versioned OCI image is required" (index . 1) -}}
{{- if not (or (regexMatch "^.+@sha256:[a-f0-9]{64}$" $image) (and (index . 0).Values.localImages (regexMatch "^.+:[A-Za-z0-9_.-]+$" $image) (not (hasSuffix ":latest" $image)))) -}}
{{- fail "supply an OCI image by sha256 digest (localImages allows local versioned tags)" -}}
{{- end -}}
{{- $image | quote -}}
{{- end }}

{{- define "rx.podSecurity" -}}
{{- $mode := (index . 0).Values.podIdentity -}}
{{- if not (has $mode (list "fixed" "assigned")) }}{{ fail "podIdentity must be fixed or assigned" }}{{ end -}}
runAsNonRoot: true
seccompProfile: {type: RuntimeDefault}
{{- if eq $mode "fixed" }}
runAsUser: {{ index . 1 }}
fsGroup: {{ index . 2 }}
{{- end }}
{{- end }}

{{- define "rx.dns" -}}
{{- $dns := .Values.global.dns -}}
{{- $port := int $dns.port -}}
{{- if or (lt $port 1) (gt $port 65535) }}{{ fail "set a valid DNS port" }}{{ end }}
- to:
    - namespaceSelector: {matchLabels: {kubernetes.io/metadata.name: {{ required "set the DNS namespace" $dns.namespace | quote }}}}
      podSelector: {matchLabels: {{ default (dict "k8s-app" "kube-dns") $dns.podLabels | toJson }} }
  ports: [{port: {{ $port }}, protocol: TCP}, {port: {{ $port }}, protocol: UDP}]
{{- end }}

{{- /* Fixed by the operator. Developer input must never become virtiofsd arguments. */ -}}
{{- define "rx.kataBuildArgs" -}}
["--xattr","--xattrmap=:ok:all:security.capability:security.capability: :bad:all:::","--modcaps=-setfcap"]
{{- end -}}

{{- /* Check the submitted Job and the final Pod after admission mutations. */ -}}
{{- define "rx.kataStorage" -}}
{{ . }}.containers.all(c, has(c.securityContext) && has(c.securityContext.readOnlyRootFilesystem) && c.securityContext.readOnlyRootFilesystem) && has({{ . }}.volumes) && {{ . }}.volumes.all(v, !has(v.emptyDir) || (has(v.emptyDir.medium) && v.emptyDir.medium == 'Memory'))
{{- end -}}

{{- /* Per Core: 50 gateway sessions, 20 pool connections and one election
       session. Keep 38 connections free and allow one pod to drain. */ -}}
{{- define "rx.connectionBudget" -}}
{{- add 38 (mul 71 (add 1 .Values.autoscaling.maxReplicas)) -}}
{{- end -}}
