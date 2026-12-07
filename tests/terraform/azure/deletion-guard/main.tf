# Empty test root for guard.tftest.hcl. This suite is EXPECTED TO FAIL: tests/terraform/azure/run.sh
# runs it and passes only when the test's cleanup destroy is refused by the lock's prevent_destroy.
terraform {
  required_version = ">= 1.11.0"
}
