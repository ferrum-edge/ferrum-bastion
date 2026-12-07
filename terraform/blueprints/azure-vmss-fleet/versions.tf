terraform {
  # OpenTofu >= 1.11 (default engine, ADR-0008) or Terraform >= 1.11.
  required_version = ">= 1.11.0"

  required_providers {
    azurerm = {
      source  = "hashicorp/azurerm"
      version = ">= 4.50.0, < 5.0.0"
    }
    cloudinit = {
      source  = "hashicorp/cloudinit"
      version = ">= 2.3.0, < 3.0.0"
    }
  }
}

provider "azurerm" {
  # null falls back to ARM_SUBSCRIPTION_ID / the Azure CLI context.
  subscription_id = var.subscription_id

  features {
    resource_group {
      prevent_deletion_if_contains_resources = true
    }
  }
}
