//! Ferrum Bastion: validate a `ferrum-stack.yaml`, render parameter files for native
//! deployment bundles (Compose, Helm, Ansible, OpenTofu/Terraform) and orchestrate those
//! native tools. See `cli/README.md` for the command reference and exit codes.

pub mod app;
pub mod baseline;
pub mod catalog;
pub mod cli;
pub mod deploy;
pub mod embedded;
pub mod error;
pub mod exec;
pub mod load;
pub mod lock;
pub mod model;
pub mod plan;
pub mod redact;
pub mod render;
pub mod runner;
pub mod schema;
pub mod secretplan;
pub mod secrets;
pub mod state;
pub mod tls;
pub mod util;
pub mod validate;
pub mod yaml;
