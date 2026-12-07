# Empty test root: every run block in *.tftest.hcl selects a module or blueprint under
# terraform/ through its module block. Run tests/terraform/azure/run.sh.
terraform {
  required_version = ">= 1.11.0"
}
