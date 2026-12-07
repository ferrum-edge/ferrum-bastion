output "user_data" {
  description = "cloud-config document (#cloud-config) that installs and starts Ferrum Edge."
  value       = local.user_data

  precondition {
    condition     = length(local.env_owned_conflicts) == 0 && length(local.secret_owned_conflicts) == 0
    error_message = "env/secret_env must not set FERRUM_MODE, FERRUM_NAMESPACE, FERRUM_ENABLE_HTTP3 or FERRUM_FILE_CONFIG_PATH; use the mode, namespace, enable_http3 and resources_yaml variables."
  }

  precondition {
    condition     = length(local.env_secret_conflicts) == 0
    error_message = "env contains secret settings (${join(", ", local.env_secret_conflicts)}); pass a provider reference through secret_env (<NAME>_AWS|_AZURE|_GCP|_VAULT) instead of a value."
  }

  precondition {
    condition     = length(local.env_suffix_conflicts) == 0
    error_message = "env contains native-suffix references (${join(", ", local.env_suffix_conflicts)}); move them to secret_env."
  }

  precondition {
    condition     = length(local.env_credential_conflicts) == 0
    error_message = "env contains secret-backend credentials (${join(", ", local.env_credential_conflicts)}); deliver them through /etc/ferrum/ferrum-edge.secrets.env on the host, or use the host identity (_AWS instance profile, _GCP service account)."
  }

  precondition {
    condition     = length(local.secret_source_conflicts) == 0
    error_message = "More than one source configured for ${join(", ", local.secret_source_conflicts)}; Ferrum Edge refuses to start with a base variable and a suffixed source (or two suffixes) for the same key."
  }
}

output "user_data_base64" {
  description = "base64 of user_data (for providers that take base64 user data)."
  value       = base64encode(local.user_data)
}

# Additive outputs (not part of the original interface).
output "user_data_base64gzip" {
  description = "base64 of gzip(user_data). cloud-init decompresses gzip user data; use it where the user-data size limit is tight (EC2: 16 KiB)."
  value       = base64gzip(local.user_data)
}

output "missing_required_settings" {
  description = "Settings the selected mode cannot start without that are absent from env/secret_env. Consumers without another delivery path should fail on a non-empty list."
  value       = local.missing_required_settings
}

output "listener_ports" {
  description = "Listener ports Edge will bind (env values or Edge defaults; 0 = disabled), keyed by setting name, plus ip_unprivileged_port_start when a listener is below 1024 (null otherwise). Callers open firewalls and map load balancers 1:1 to these ports."
  value = merge(local.listener_ports, {
    unprivileged_port_start = local.low_port_floor
  })
}
