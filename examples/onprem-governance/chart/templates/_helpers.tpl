{{- define "poc.security" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
capabilities: {drop: ["ALL"]}
{{- end -}}
{{- define "poc.podSecurity" -}}
runAsNonRoot: true
seccompProfile: {type: RuntimeDefault}
{{- end -}}
{{- define "poc.apps" -}}
{{- concat (.Files.Get "files/apps.json" | fromJsonArray) (.Values.extraApplications | default list) | toJson -}}
{{- end -}}
