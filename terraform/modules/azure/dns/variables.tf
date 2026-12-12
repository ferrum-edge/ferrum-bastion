variable "zone_name" {
  description = "Existing Azure DNS zone (public or private) that receives the record, for example example.com."
  type        = string
}

variable "zone_resource_group_name" {
  description = "Resource group of the DNS zone."
  type        = string
}

variable "private_zone" {
  description = "true for an Azure Private DNS zone, false for a public Azure DNS zone."
  type        = bool
  default     = false
}

variable "record_name" {
  description = "Relative record name, for example api (use @ for the apex)."
  type        = string
}

variable "addresses" {
  description = "IPv4 addresses for the A record (the load balancer frontend)."
  type        = list(string)
}

variable "ttl" {
  description = "Record TTL in seconds."
  type        = number
  default     = 300
}

variable "tags" {
  description = "Tags applied to the record set."
  type        = map(string)
  default     = {}
}
