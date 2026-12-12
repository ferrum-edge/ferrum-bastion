terraform {
  # OpenTofu >= 1.8 or Terraform >= 1.6. Remote state with locking is the customer's (S3 backend with
  # use_lockfile, or DynamoDB); ferrum-bastion writes backend.tf from the stack file (ADR-0008).
  required_version = ">= 1.6.0"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = ">= 6.0, < 7.0"
    }
  }
}

provider "aws" {
  region = var.region

  # Ownership tags on every taggable resource (render contract section 7). Instances launched by the
  # Auto Scaling group get the same tags through the launch template (module input `tags`).
  default_tags {
    tags = local.labels
  }
}
