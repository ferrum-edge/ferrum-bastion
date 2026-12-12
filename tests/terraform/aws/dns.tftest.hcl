# terraform/modules/aws/dns with a mocked aws provider.

mock_provider "aws" {
  mock_data "aws_route53_zone" {
    defaults = { zone_id = "Z0123456789ABCDEFGHIJ" }
  }
}

variables {
  record_names          = ["api", "edge"]
  alias_target_dns_name = "demo-prod-nlb-0123456789.elb.eu-west-1.amazonaws.com"
  alias_target_zone_id  = "Z2IFOLAFXWLO4F"
}

run "alias_records_in_existing_zone" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/dns"
  }

  variables {
    zone_name = "example.com"
  }

  assert {
    condition     = length(aws_route53_record.alias) == 2 && alltrue([for r in aws_route53_record.alias : r.type == "A" && r.zone_id == "Z0123456789ABCDEFGHIJ"])
    error_message = "one A alias per name in the looked-up zone"
  }

  assert {
    condition     = alltrue([for r in aws_route53_record.alias : one(r.alias).evaluate_target_health == true])
    error_message = "alias records must evaluate target health"
  }
}

run "ipv6_adds_aaaa" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/dns"
  }

  variables {
    zone_id = "Z0999999999999999999Z"
    ipv6    = true
  }

  assert {
    condition     = length(aws_route53_record.alias) == 4 && length(data.aws_route53_zone.this) == 0
    error_message = "A + AAAA per name, no zone lookup when zone_id is given"
  }
}
