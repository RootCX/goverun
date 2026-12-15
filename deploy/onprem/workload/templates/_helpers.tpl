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
