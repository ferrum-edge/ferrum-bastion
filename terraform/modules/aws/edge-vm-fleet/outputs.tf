output "gateway_endpoints" {
  description = "Client endpoints on the NLB: list of {name, address, port, protocol} (render contract section 5)."
  value = concat(
    var.enable_http_listener ? [{ name = "http", address = aws_lb.this.dns_name, port = var.http_port, protocol = "tcp" }] : [],
    var.enable_https_listener ? [{ name = "https", address = aws_lb.this.dns_name, port = var.https_port, protocol = "tcp" }] : [],
    var.enable_https_listener && var.enable_http3 ? [{ name = "http3", address = aws_lb.this.dns_name, port = var.https_port, protocol = "udp" }] : [],
  )
}

output "lb_arn" {
  description = "NLB ARN."
  value       = aws_lb.this.arn
}

output "lb_dns_name" {
  description = "NLB DNS name."
  value       = aws_lb.this.dns_name
}

output "lb_zone_id" {
  description = "NLB canonical hosted zone ID (for Route 53 alias records)."
  value       = aws_lb.this.zone_id
}

output "target_group_arns" {
  description = "Target group ARNs (http_port, then https_port)."
  value       = local.target_group_arns
}

output "autoscaling_group_name" {
  description = "Auto Scaling group name."
  value       = aws_autoscaling_group.this.name
}

output "launch_template_id" {
  description = "Launch template ID."
  value       = aws_launch_template.this.id
}

output "security_group_ids" {
  description = "Security group IDs: fleet (instances), admin (operators; empty by default), lb (NLB)."
  value = {
    fleet = aws_security_group.fleet.id
    admin = aws_security_group.admin.id
    lb    = aws_security_group.lb.id
  }
}

output "instance_role_arn" {
  description = "Instance role ARN (grant additional access here, never broader secret access)."
  value       = aws_iam_role.instance.arn
}

output "instance_role_name" {
  description = "Instance role name."
  value       = aws_iam_role.instance.name
}

output "instance_ids" {
  description = "IDs of running instances at the last refresh (hosts for the Ansible community.aws.aws_ssm connection)."
  value       = data.aws_instances.fleet.ids
}

output "instance_private_ips" {
  description = "Private IPv4 addresses of running instances at the last refresh."
  value       = data.aws_instances.fleet.private_ips
}

output "architecture" {
  description = "Instance architecture (arm64 or x86_64) and the release asset it selects."
  value       = { ec2 = local.arch, binary = local.binary_arch }
}

output "ami_id" {
  description = "AMI the launch template uses."
  value       = local.ami_id
}

output "edge_env" {
  description = "Non-secret Edge settings written to /etc/ferrum/ferrum-edge.env (references only; no secret values)."
  value       = local.edge_env
}

output "user_data" {
  description = "Rendered cloud-config (uncompressed) for inspection."
  value       = module.cloud_init.user_data
}
