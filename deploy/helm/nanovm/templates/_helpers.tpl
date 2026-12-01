{{/*
Expand the name of the chart.
*/}}
{{- define "nanovm.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Fully qualified app name. Truncated at 63 chars because some Kubernetes
name fields are limited to that.
*/}}
{{- define "nanovm.fullname" -}}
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

{{/*
Common labels applied to every object.
*/}}
{{- define "nanovm.labels" -}}
app.kubernetes.io/name: {{ include "nanovm.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" }}
{{- end -}}

{{/*
Selector labels.
*/}}
{{- define "nanovm.selectorLabels" -}}
app.kubernetes.io/name: {{ include "nanovm.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/*
Name of the Secret holding NANOVM_API_TOKENS — either the one this
chart creates from `.Values.config.apiTokens` or an existing one
referenced via `.Values.tokensSecret.existingSecret`. Operators
managing tokens out-of-band (sealed-secrets / ExternalSecrets / a
secret operator) set `existingSecret` to point at their own Secret;
the chart then stops creating its own `*-tokens` and the Deployment
mounts theirs.
*/}}
{{- define "nanovm.secretName" -}}
{{- if .Values.tokensSecret.existingSecret -}}
{{- .Values.tokensSecret.existingSecret -}}
{{- else -}}
{{- include "nanovm.fullname" . -}}-tokens
{{- end -}}
{{- end -}}

{{/*
Render-time validation. Included once from the Deployment so bad values
fail `helm lint/template/install` instead of producing a pod that
crash-loops or, worse, silently runs a different backend than intended.
*/}}
{{- define "nanovm.validate" -}}
{{- $backend := .Values.config.backend | default "mock" -}}
{{- if not (has $backend (list "mock" "fleet")) -}}
{{- fail (printf "config.backend=%q is not supported; use \"mock\" or \"fleet\"" $backend) -}}
{{- end -}}
{{- if and .Values.kvm.enabled (gt (int .Values.kvm.devicePluginRequest) 0) -}}
{{- fail "kvm.enabled and kvm.devicePluginRequest are mutually exclusive — pick exactly one" -}}
{{- end -}}
{{- if eq $backend "fleet" -}}
{{- if not (or .Values.kvm.enabled (gt (int .Values.kvm.devicePluginRequest) 0)) -}}
{{- fail "config.backend=fleet needs /dev/kvm: set kvm.enabled=true or kvm.devicePluginRequest>=1" -}}
{{- end -}}
{{- if not .Values.config.fleet.prerequisitesConfirmed -}}
{{- fail "config.backend=fleet is opt-in: confirm /dev/kvm nodes, a delegated cgroup tree and a writable persistent volume exist (docs/production-runbook.md), then set config.fleet.prerequisitesConfirmed=true" -}}
{{- end -}}
{{- end -}}
{{- if and .Values.persistence.enabled (gt (int .Values.replicaCount) 1) -}}
{{- fail "persistence.enabled supports exactly one replica (ReadWriteOnce state, single-writer recovery journal); set replicaCount=1" -}}
{{- end -}}
{{- if and .Values.persistence.existingClaim (not .Values.persistence.enabled) -}}
{{- fail "persistence.existingClaim is set but persistence.enabled=false" -}}
{{- end -}}
{{- end -}}

{{/*
Name of the PVC backing /var/lib/nanovm.
*/}}
{{- define "nanovm.claimName" -}}
{{- default (printf "%s-state" (include "nanovm.fullname" .)) .Values.persistence.existingClaim -}}
{{- end -}}
