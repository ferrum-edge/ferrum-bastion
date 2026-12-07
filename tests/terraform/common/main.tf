# Empty test root: every run block in edge_cloud_init.tftest.hcl selects
# terraform/modules/common/edge-cloud-init through its module block.
terraform {
  required_version = ">= 1.8.0"
}
