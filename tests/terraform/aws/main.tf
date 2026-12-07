# Test root for the AWS modules and blueprints. Every run block in *.tftest.hcl selects the module or
# blueprint under test with a module block; the aws provider is always mocked (no credentials, no
# cloud calls). Run with tests/terraform/aws/run.sh.
terraform {
  required_version = ">= 1.8.0"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = ">= 6.0, < 7.0"
    }
  }
}
