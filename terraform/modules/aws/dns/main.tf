# Route 53 alias records for the gateway NLB in an EXISTING hosted zone (ownership: referenced).
# Bastion never creates or delegates hosted zones: domains belong to the customer.

variable "zone_id" {
  description = "Existing hosted zone ID. Either zone_id or zone_name is required."
  type        = string
  default     = null
}

variable "zone_name" {
  description = "Existing hosted zone name (looked up when zone_id is null)."
  type        = string
  default     = null
}

variable "private_zone" {
  description = "Look up a private hosted zone by name."
  type        = bool
  default     = false
}

variable "record_names" {
  description = "Record names (relative to the zone or fully qualified) to alias to the target."
  type        = list(string)

  validation {
    condition     = length(var.record_names) > 0
    error_message = "record_names must contain at least one name."
  }
}

variable "alias_target_dns_name" {
  description = "DNS name of the alias target (the NLB)."
  type        = string
}

variable "alias_target_zone_id" {
  description = "Canonical hosted zone ID of the alias target (aws_lb.zone_id)."
  type        = string
}

variable "ipv6" {
  description = "Also create AAAA alias records (only when the target is dualstack)."
  type        = bool
  default     = false
}

data "aws_route53_zone" "this" {
  count        = var.zone_id == null ? 1 : 0
  name         = var.zone_name
  private_zone = var.private_zone

  lifecycle {
    precondition {
      condition     = var.zone_name != null
      error_message = "Set zone_id or zone_name."
    }
  }
}

locals {
  zone_id = var.zone_id != null ? var.zone_id : data.aws_route53_zone.this[0].zone_id
  records = {
    for pair in setproduct(var.record_names, var.ipv6 ? ["A", "AAAA"] : ["A"]) :
    "${pair[0]}-${pair[1]}" => { name = pair[0], type = pair[1] }
  }
}

resource "aws_route53_record" "alias" {
  for_each = local.records

  zone_id = local.zone_id
  name    = each.value.name
  type    = each.value.type

  alias {
    name                   = var.alias_target_dns_name
    zone_id                = var.alias_target_zone_id
    evaluate_target_health = true
  }
}

output "fqdns" {
  description = "Fully qualified names of the created records (deduplicated across A/AAAA)."
  value       = distinct([for r in aws_route53_record.alias : r.fqdn])
}

output "zone_id" {
  description = "Hosted zone the records live in."
  value       = local.zone_id
}
