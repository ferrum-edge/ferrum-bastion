# Cloud SQL for PostgreSQL for Ferrum Edge database mode.
#
# Private IP only (Private Service Access, ipv4_enabled = false, ENCRYPTED_ONLY), deletion
# protection on both layers, automated backups with point-in-time recovery.
#
# Edge reads FERRUM_DB_URL (upstream docs/configuration.md:241), a postgres:// URL with a
# password; upstream documents no IAM/token authentication for the database connection, so Edge
# uses a built-in user. Its password comes from an ephemeral random_password and reaches Cloud SQL
# (password_wo) and Secret Manager (secret_data_wo) only through write-only arguments, so it is
# never in Terraform state. The fleet references the URL as
# FERRUM_DB_URL_GCP = projects/<p>/secrets/<id>/versions/latest (FEATURES.md:400).

locals {
  labels = {
    for k, v in var.labels :
    substr(replace(replace(lower(k), "/[^a-z0-9_-]/", "_"), "/^([^a-z])/", "l$1"), 0, 63) =>
    substr(replace(lower(v), "/[^a-z0-9_-]/", "-"), 0, 63)
  }

  db_url_secret_ref = "projects/${var.project_id}/secrets/${var.database_url_secret_id}/versions/latest"
}

# ---- Private Service Access -----------------------------------------------------------------

resource "google_compute_global_address" "psa" {
  count = var.create_private_service_access ? 1 : 0

  project       = var.project_id
  name          = "${var.name}-psa"
  purpose       = "VPC_PEERING"
  address_type  = "INTERNAL"
  prefix_length = var.psa_prefix_length
  network       = var.network_self_link
  labels        = local.labels
}

resource "google_service_networking_connection" "psa" {
  count = var.create_private_service_access ? 1 : 0

  network                 = var.network_self_link
  service                 = "servicenetworking.googleapis.com"
  reserved_peering_ranges = [google_compute_global_address.psa[0].name]
}

# ---- Instance -------------------------------------------------------------------------------

resource "google_sql_database_instance" "this" {
  #checkov:skip=CKV_GCP_6:TLS is always required (ssl_mode ENCRYPTED_ONLY). Client-certificate mTLS is opt-in via var.ssl_mode with certificates issued out of band: issuing them here (google_sql_ssl_cert) would put the private key in state, contrary to ADR-0006.
  #checkov:skip=CKV_GCP_79:POSTGRES_16 is the version upstream Ferrum Edge CI and compose use (docs/docker.md:269); upstream documents no minimum. Override with var.database_version.
  #checkov:skip=CKV_GCP_108:log_hostname makes the server reverse-resolve every connection; log_connections already records the client IP. Opt in via var.additional_database_flags.
  #checkov:skip=CKV_GCP_111:log_statement would write DDL/DML text to Cloud Logging, including ALTER ROLE ... PASSWORD and gateway configuration rows that can carry credentials. Opt in via var.additional_database_flags.
  #checkov:skip=CKV_GCP_145:Same as CKV_GCP_111 (log_statement ddl/mod); opt in via var.additional_database_flags.
  #checkov:skip=CKV_GCP_110:pgAudit statement auditing has the same credential exposure as log_statement and is a per-customer audit decision; enable it via var.additional_database_flags (cloudsql.enable_pgaudit, pgaudit.log). Admin API activity is in Cloud Audit Logs.
  #checkov:skip=CKV2_GCP_13:log_duration logs one line per statement (Edge polls its configuration tables) for log cost without security signal; Query Insights is enabled for latency.
  project             = var.project_id
  region              = var.region
  name                = var.name
  database_version    = var.database_version
  encryption_key_name = var.encryption_key_name
  deletion_protection = var.deletion_protection

  settings {
    edition                     = var.edition
    tier                        = var.tier
    availability_type           = var.availability_type
    disk_type                   = "PD_SSD"
    disk_size                   = var.disk_size_gb
    disk_autoresize             = true
    deletion_protection_enabled = var.deletion_protection
    user_labels                 = local.labels

    ip_configuration {
      ipv4_enabled       = false
      private_network    = var.network_self_link
      allocated_ip_range = var.create_private_service_access ? google_compute_global_address.psa[0].name : var.allocated_ip_range
      ssl_mode           = var.ssl_mode
    }

    backup_configuration {
      enabled                        = true
      start_time                     = var.backup_start_time
      point_in_time_recovery_enabled = true
      transaction_log_retention_days = var.transaction_log_retention_days

      backup_retention_settings {
        retained_backups = var.retained_backups
        retention_unit   = "COUNT"
      }
    }

    dynamic "maintenance_window" {
      for_each = var.maintenance_window == null ? [] : [var.maintenance_window]
      content {
        day  = maintenance_window.value.day
        hour = maintenance_window.value.hour
      }
    }

    # Managed flags are static blocks (kept in lexical order) so reviewers and
    # scanners see them. Connection, checkpoint, lock-wait and temp-file logging on. Successful
    # statements are not logged (log_min_duration_statement = -1, log_statement unset) because Edge
    # writes gateway configuration, which can carry credentials, into this database; a failing
    # statement is logged as PostgreSQL does by default, without bind parameter values
    # (log_parameter_max_length_on_error defaults to 0).
    dynamic "database_flags" {
      for_each = var.iam_authentication ? ["on"] : []
      content {
        name  = "cloudsql.iam_authentication"
        value = database_flags.value
      }
    }
    database_flags {
      name  = "log_checkpoints"
      value = "on"
    }
    database_flags {
      name  = "log_connections"
      value = "on"
    }
    database_flags {
      name  = "log_disconnections"
      value = "on"
    }
    database_flags {
      name  = "log_error_verbosity"
      value = "default"
    }
    database_flags {
      name  = "log_lock_waits"
      value = "on"
    }
    database_flags {
      name  = "log_min_duration_statement"
      value = "-1"
    }
    database_flags {
      name  = "log_min_error_statement"
      value = "error"
    }
    database_flags {
      name  = "log_min_messages"
      value = "error"
    }
    database_flags {
      name  = "log_temp_files"
      value = "0"
    }
    dynamic "database_flags" {
      for_each = var.additional_database_flags
      content {
        name  = database_flags.key
        value = database_flags.value
      }
    }

    insights_config {
      query_insights_enabled  = true
      record_application_tags = false
      record_client_address   = false
    }
  }

  depends_on = [google_service_networking_connection.psa]
}

resource "google_sql_database" "ferrum" {
  project  = var.project_id
  instance = google_sql_database_instance.this.name
  name     = var.database_name
}

ephemeral "random_password" "edge" {
  length  = 40
  special = false
}

# Persist the generated password once per edge_password_version in Secret Manager (write-only,
# never in state), then read it back ephemerally so google_sql_user.edge and the database_url
# secret always receive the exact same password even if an apply fails partway and is retried.
resource "google_secret_manager_secret" "edge_password" {
  count = var.create_edge_user ? 1 : 0

  project   = var.project_id
  secret_id = "${var.database_url_secret_id}-password"
  labels    = local.labels

  replication {
    dynamic "auto" {
      for_each = length(var.secret_replica_locations) == 0 ? [1] : []
      content {}
    }

    dynamic "user_managed" {
      for_each = length(var.secret_replica_locations) > 0 ? [1] : []
      content {
        dynamic "replicas" {
          for_each = var.secret_replica_locations
          content {
            location = replicas.value
          }
        }
      }
    }
  }
}

resource "google_secret_manager_secret_version" "edge_password" {
  count = var.create_edge_user ? 1 : 0

  secret                 = google_secret_manager_secret.edge_password[0].id
  secret_data_wo         = ephemeral.random_password.edge.result
  secret_data_wo_version = var.edge_password_version
}

ephemeral "google_secret_manager_secret_version" "edge_password" {
  count = var.create_edge_user ? 1 : 0

  project = var.project_id
  secret  = google_secret_manager_secret.edge_password[0].secret_id
  version = google_secret_manager_secret_version.edge_password[0].version

  depends_on = [google_secret_manager_secret_version.edge_password]
}

# Users created through the Cloud SQL API join cloudsqlsuperuser; Edge needs DDL rights in its
# database because it applies migrations at startup (upstream docs/migrations.md:17).
resource "google_sql_user" "edge" {
  count = var.create_edge_user ? 1 : 0

  project             = var.project_id
  instance            = google_sql_database_instance.this.name
  name                = var.edge_user_name
  type                = "BUILT_IN"
  password_wo         = ephemeral.google_secret_manager_secret_version.edge_password[0].secret_data
  password_wo_version = var.edge_password_version
  # Objects owned by the user would block DROP ROLE on destroy; leave the role with the instance.
  deletion_policy = "ABANDON"
}

resource "google_secret_manager_secret" "database_url" {
  count = var.create_edge_user ? 1 : 0

  project   = var.project_id
  secret_id = var.database_url_secret_id
  labels    = local.labels

  replication {
    dynamic "auto" {
      for_each = length(var.secret_replica_locations) == 0 ? [1] : []
      content {}
    }

    dynamic "user_managed" {
      for_each = length(var.secret_replica_locations) > 0 ? [1] : []
      content {
        dynamic "replicas" {
          for_each = var.secret_replica_locations
          content {
            location = replicas.value
          }
        }
      }
    }
  }
}

resource "google_secret_manager_secret_version" "database_url" {
  count = var.create_edge_user ? 1 : 0

  secret                 = google_secret_manager_secret.database_url[0].id
  secret_data_wo         = "postgres://${var.edge_user_name}:${ephemeral.google_secret_manager_secret_version.edge_password[0].secret_data}@${google_sql_database_instance.this.private_ip_address}:5432/${var.database_name}"
  secret_data_wo_version = var.edge_password_version

  depends_on = [google_sql_user.edge, google_sql_database.ferrum]
}
