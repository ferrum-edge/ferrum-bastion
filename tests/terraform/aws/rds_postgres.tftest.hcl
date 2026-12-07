# terraform/modules/aws/rds-postgres with a mocked aws provider.

mock_provider "aws" {
  mock_data "aws_partition" {
    defaults = { partition = "aws", dns_suffix = "amazonaws.com" }
  }
  mock_data "aws_iam_policy_document" {
    defaults = { json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:iam::111122223333:role/demo-prod-rdsmon" }
  }
  mock_resource "aws_security_group" {
    defaults = { id = "sg-0db0000000000000a" }
  }
  mock_resource "aws_db_instance" {
    defaults = {
      address = "demo-prod-edge.abcdefghijkl.eu-west-1.rds.amazonaws.com"
      master_user_secret = [{
        secret_arn    = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:rds!db-0123-AbCdEf"
        kms_key_id    = "arn:aws:kms:eu-west-1:111122223333:key/0000"
        secret_status = "active"
      }]
    }
  }
  mock_resource "aws_secretsmanager_secret" {
    defaults = { arn = "arn:aws:secretsmanager:eu-west-1:111122223333:secret:demo-prod-edge/ferrum-edge/db-url-AbCdEf" }
  }
}

variables {
  name                       = "demo-prod-edge"
  tags                       = { "managed-by" = "ferrum-bastion", "bastion-stack" = "demo", "bastion-environment" = "prod" }
  vpc_id                     = "vpc-0123456789abcdef0"
  subnet_ids                 = ["subnet-0aaaaaaaaaaaaaaa1", "subnet-0aaaaaaaaaaaaaaa2"]
  allowed_security_group_ids = ["sg-0f1ee70000000000a"]
}

run "no_password_in_state_and_encrypted" {
  command = apply # mocked: no cloud calls; computed values come from the mock defaults above

  module {
    source = "../../../terraform/modules/aws/rds-postgres"
  }

  assert {
    condition     = aws_db_instance.this.manage_master_user_password == true && aws_db_instance.this.password == null
    error_message = "the master password must be RDS-managed (never in state)"
  }

  assert {
    condition = (
      aws_db_instance.this.storage_encrypted == true &&
      aws_db_instance.this.storage_type == "gp3" &&
      aws_db_instance.this.publicly_accessible == false &&
      aws_db_instance.this.deletion_protection == true &&
      aws_db_instance.this.multi_az == true &&
      aws_db_instance.this.skip_final_snapshot == false &&
      aws_db_instance.this.backup_retention_period == 7 &&
      aws_db_instance.this.copy_tags_to_snapshot == true
    )
    error_message = "encrypted, private, deletion-protected, Multi-AZ, backed-up database expected"
  }

  assert {
    condition     = contains([for p in aws_db_parameter_group.this.parameter : "${p.name}=${p.value}"], "rds.force_ssl=1") && aws_db_parameter_group.this.family == "postgres16"
    error_message = "TLS must be forced through the parameter group"
  }

  assert {
    condition = (
      length(aws_vpc_security_group_ingress_rule.from_sg) == 1 &&
      aws_vpc_security_group_ingress_rule.from_sg["sg-0f1ee70000000000a"].referenced_security_group_id == "sg-0f1ee70000000000a" &&
      aws_vpc_security_group_ingress_rule.from_sg["sg-0f1ee70000000000a"].from_port == 5432 &&
      length(aws_vpc_security_group_ingress_rule.from_cidr) == 0
    )
    error_message = "the database must accept connections only from the fleet security group"
  }

  assert {
    condition     = output.master_user_secret_arn == "arn:aws:secretsmanager:eu-west-1:111122223333:secret:rds!db-0123-AbCdEf"
    error_message = "the managed master secret ARN must be an output"
  }

  assert {
    condition     = output.database_url_secret_arn == "arn:aws:secretsmanager:eu-west-1:111122223333:secret:demo-prod-edge/ferrum-edge/db-url-AbCdEf" && aws_secretsmanager_secret.url[0].name == "demo-prod-edge/ferrum-edge/db-url"
    error_message = "an empty URL secret must be created and exposed by ARN"
  }

  assert {
    condition     = aws_db_instance.this.tags["managed-by"] == "ferrum-bastion" && aws_secretsmanager_secret.url[0].tags["bastion-stack"] == "demo"
    error_message = "ownership tags expected"
  }

  assert {
    condition     = length(aws_iam_role.monitoring) == 1 && aws_db_instance.this.monitoring_interval == 60 && aws_db_instance.this.performance_insights_enabled == false
    error_message = "enhanced monitoring on, Performance Insights opt-in"
  }
}

run "performance_insights_and_single_az_options" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/rds-postgres"
  }

  variables {
    multi_az                     = false
    performance_insights_enabled = true
    engine_version               = "17"
  }

  assert {
    condition     = aws_db_instance.this.multi_az == false && aws_db_instance.this.performance_insights_enabled == true && aws_db_parameter_group.this.family == "postgres17"
    error_message = "options must flow through"
  }
}

run "rejects_unreachable_database" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/rds-postgres"
  }

  variables {
    allowed_security_group_ids = []
  }

  expect_failures = [aws_db_instance.this]
}

run "rejects_world_open_cidr" {
  command = plan

  module {
    source = "../../../terraform/modules/aws/rds-postgres"
  }

  variables {
    allowed_cidr_blocks = ["0.0.0.0/0"]
  }

  expect_failures = [var.allowed_cidr_blocks]
}
