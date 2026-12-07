variable "project_id" {
  description = "Project that owns the Cloud DNS managed zone."
  type        = string
}

variable "managed_zone" {
  description = "Name of an existing Cloud DNS managed zone (public or private)."
  type        = string
}

variable "record_name" {
  description = "Fully qualified record name with trailing dot, for example api.example.com."
  type        = string

  validation {
    condition     = endswith(var.record_name, ".")
    error_message = "record_name must be fully qualified and end with a dot."
  }
}

variable "replaces_existing" {
  description = "Acknowledges that an existing A record set named record_name in the zone is replaced on apply and deleted on destroy (google_dns_record_set is authoritative). Must be true."
  type        = bool
  default     = false

  validation {
    condition     = var.replaces_existing
    error_message = "replaces_existing must be true: google_dns_record_set replaces an existing A record set named record_name on apply and deletes it on destroy. Use a name nothing else serves, or one this stack may take over."
  }
}

variable "addresses" {
  description = "IPv4 addresses for the A record (the load balancer address)."
  type        = list(string)
}

variable "ttl" {
  description = "Record TTL in seconds."
  type        = number
  default     = 300
}
