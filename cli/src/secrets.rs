//! Secret resolution (ADR-0006). Values are resolved only at deploy time, held as
//! [`SecretValue`], registered with the [`Redactor`] and handed only to a target secret store
//! (Kubernetes Secret via stdin, 0600 env files) or a child-process environment.

use crate::error::{BastionError, Exit, Result};
use crate::model::{Effective, SecretRef};
use crate::redact::{Redactor, SecretValue};
use crate::runner::{CommandSpec, RunError, Runner};
use crate::util::{create_dir_mode, random_alphanumeric, write_atomic};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

pub const GENERATED_FILE: &str = "generated.env";
/// Internal generated value: password of the `nexus` role in the managed compose PostgreSQL.
pub const NEXUS_DB_PASSWORD: &str = "_nexusDbPassword";
pub const DEFAULT_LENGTH: usize = 48;

/// Length of a generated `spec.secrets` value whose `generate.length` is unset. oauth2-proxy
/// needs a 16, 24 or 32-byte cookie secret, so `foundryOidcCookieSecret` gets 32 characters.
pub fn default_generated_length(name: &str) -> usize {
    if name == crate::secretplan::FOUNDRY_OIDC_COOKIE_SECRET {
        crate::secretplan::FOUNDRY_OIDC_COOKIE_LENGTH
    } else {
        DEFAULT_LENGTH
    }
}

/// What to do about a `nexusSecretKey` that is too short for Nexus (`BST-6112`).
pub fn nexus_key_length_hint() -> String {
    format!(
        "supply a NEXUS_SECRET_KEY of at least 32 characters (or use `generate: {{}}`, which generates {} characters)",
        default_generated_length(crate::secretplan::NEXUS_SECRET_KEY)
    )
}

/// Local store for values Bastion generates (`<state>/secrets/<stack>/<env>/generated.env`,
/// directory 0700, file 0600), so later deployments reuse them.
#[derive(Debug)]
pub struct LocalStore {
    pub dir: PathBuf,
    lock: Mutex<()>,
}

impl LocalStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        LocalStore {
            dir: dir.into(),
            lock: Mutex::new(()),
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join(GENERATED_FILE)
    }

    fn read_all(&self) -> Result<BTreeMap<String, String>> {
        let p = self.file();
        let text = match std::fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(BastionError::io(p.display(), e)),
        };
        Ok(text
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect())
    }

    /// Whether `name` already has a persisted generated value in this local store.
    pub fn has_generated(&self, name: &str) -> Result<bool> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.read_all()?.contains_key(name))
    }

    /// Return the persisted generated value for `name` if present in this local store, without
    /// creating a new value.
    pub fn get_generated(&self, name: &str) -> Result<Option<SecretValue>> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.read_all()?.remove(name).map(SecretValue::new))
    }

    /// The stored value for `name`, generating and persisting one of `length` characters
    /// (alphanumeric, OS RNG) if absent.
    pub fn get_or_create(&self, name: &str, length: usize) -> Result<SecretValue> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.read_all()?;
        if let Some(v) = all.get(name) {
            return Ok(SecretValue::new(v.clone()));
        }
        let v = random_alphanumeric(length.max(16))?;
        all.insert(name.to_string(), v.clone());
        create_dir_mode(&self.dir, 0o700)?;
        let body: String = all.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        write_atomic(&self.file(), body.as_bytes(), Some(0o600))?;
        Ok(SecretValue::new(v))
    }

    /// A generated certificate and key stored as `<name>.crt` / `<name>.key` (0600), created
    /// on first use from `common_name` and `sans` and reused afterwards.
    pub fn get_or_create_tls(
        &self,
        name: &str,
        common_name: &str,
        sans: &[String],
    ) -> Result<(String, SecretValue)> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let crt = self.dir.join(format!("{name}.crt"));
        let key = self.dir.join(format!("{name}.key"));
        if crt.is_file() && key.is_file() {
            let c =
                std::fs::read_to_string(&crt).map_err(|e| BastionError::io(crt.display(), e))?;
            let k =
                std::fs::read_to_string(&key).map_err(|e| BastionError::io(key.display(), e))?;
            return Ok((c, SecretValue::new(k)));
        }
        let g = crate::tls::generate(common_name, sans)?;
        create_dir_mode(&self.dir, 0o700)?;
        // A certificate without its key goes first: were this run cut off between the two writes,
        // the next one would take the old certificate and the new key for a pair.
        match std::fs::remove_file(&crt) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(BastionError::io(crt.display(), e));
            }
            _ => {}
        }
        // Leaf first, then the issuing CA: a complete chain for clients that pin the CA.
        let chain = format!("{}{}", g.cert_pem, g.ca_pem);
        write_atomic(&key, g.key_pem.expose().as_bytes(), Some(0o600))?;
        write_atomic(&crt, chain.as_bytes(), Some(0o600))?;
        Ok((chain, g.key_pem))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.read_all()
            .map(|a| a.contains_key(name))
            .unwrap_or(false)
    }
}

/// Resolves secret references through the external CLIs of each backend.
pub struct Resolver<'a> {
    pub runner: &'a dyn Runner,
    pub redactor: Redactor,
    pub base_dir: PathBuf,
    pub store: LocalStore,
    pub timeout: Duration,
    cache: Mutex<BTreeMap<String, SecretValue>>,
}

fn missing_tool(tool: &str, what: &str) -> BastionError {
    BastionError::missing(
        "BST-6100",
        format!("{tool} is required to read {what} but is not installed"),
    )
}

impl<'a> Resolver<'a> {
    pub fn new(
        runner: &'a dyn Runner,
        redactor: Redactor,
        base_dir: &Path,
        store_dir: &Path,
    ) -> Self {
        Resolver {
            runner,
            redactor,
            base_dir: base_dir.to_path_buf(),
            store: LocalStore::new(store_dir),
            timeout: Duration::from_secs(60),
            cache: Mutex::new(BTreeMap::new()),
        }
    }

    fn run_cli(&self, tool: &str, args: Vec<String>, what: &str) -> Result<String> {
        let spec = CommandSpec::new(tool, args)
            .timeout(self.timeout)
            .sensitive();
        let out = self.runner.run(&spec).map_err(|e| match e {
            RunError::NotFound(_) => missing_tool(tool, what),
            RunError::Io(m) => BastionError::failure("BST-6101", format!("{tool}: {m}")),
            e @ RunError::Interrupted(_) => BastionError::failure("BST-6005", e.to_string()),
        })?;
        if !out.success() {
            let msg = self.redactor.redact(out.stderr.trim());
            return Err(BastionError::failure(
                "BST-6102",
                format!(
                    "{tool} could not read {what} (exit {:?}){}",
                    out.status,
                    if msg.is_empty() {
                        String::new()
                    } else {
                        format!(": {msg}")
                    }
                ),
            ));
        }
        Ok(out.stdout.trim_end_matches(['\n', '\r']).to_string())
    }

    /// Resolve one reference. `name` is the `spec.secrets` key (for messages and the store).
    pub fn resolve(&self, name: &str, r: &SecretRef) -> Result<SecretValue> {
        if let Some(v) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return Ok(v.clone());
        }
        let what = format!("secret '{name}' ({})", r.describe());
        let value = match r {
            SecretRef::Generate(g) => self.store.get_or_create(
                name,
                g.length.unwrap_or_else(|| default_generated_length(name)),
            )?,
            SecretRef::Env(var) => match std::env::var(var) {
                Ok(v) if !v.is_empty() => SecretValue::new(v),
                _ => {
                    return Err(BastionError::usage(
                        "BST-6103",
                        format!("{what}: environment variable {var} is not set"),
                    ));
                }
            },
            SecretRef::File(p) => {
                let path = crate::util::normalize_path(&self.base_dir.join(p));
                let text = std::fs::read_to_string(&path).map_err(|e| {
                    BastionError::usage("BST-6104", format!("{what}: {}: {e}", path.display()))
                })?;
                SecretValue::new(text.trim_end_matches(['\n', '\r']).to_string())
            }
            SecretRef::Kubernetes(_) | SecretRef::ExternalSecret(_) => {
                return Err(BastionError::new(
                    Exit::Usage,
                    "BST-6105",
                    format!(
                        "{what} lives in the cluster and is referenced there; Bastion does not read it"
                    ),
                ));
            }
            SecretRef::Aws(a) => {
                let mut args = vec![
                    "secretsmanager".to_string(),
                    "get-secret-value".into(),
                    "--secret-id".into(),
                    a.secret_id.clone(),
                    "--query".into(),
                    "SecretString".into(),
                    "--output".into(),
                    "text".into(),
                ];
                if let Some(r) = &a.region {
                    args.push("--region".into());
                    args.push(r.clone());
                }
                let raw = self.run_cli("aws", args, &what)?;
                match &a.json_key {
                    Some(k) => {
                        self.redactor.add(&raw);
                        let v: serde_json::Value = serde_json::from_str(&raw).map_err(|_| {
                            BastionError::failure(
                                "BST-6106",
                                format!("{what}: SecretString is not JSON"),
                            )
                        })?;
                        let s = v
                            .get(k)
                            .and_then(serde_json::Value::as_str)
                            .ok_or_else(|| {
                                BastionError::failure(
                                    "BST-6106",
                                    format!("{what}: JSON key '{k}' not found, or its value is not a string"),
                                )
                            })?;
                        SecretValue::new(s.to_string())
                    }
                    None => SecretValue::new(raw),
                }
            }
            SecretRef::Azure(a) => SecretValue::new(self.run_cli(
                "az",
                vec![
                    "keyvault".into(),
                    "secret".into(),
                    "show".into(),
                    "--vault-name".into(),
                    a.vault_name.clone(),
                    "--name".into(),
                    a.secret_name.clone(),
                    "--query".into(),
                    "value".into(),
                    "--output".into(),
                    "tsv".into(),
                ],
                &what,
            )?),
            SecretRef::Gcp(g) => SecretValue::new(self.run_cli(
                "gcloud",
                vec![
                    "secrets".into(),
                    "versions".into(),
                    "access".into(),
                    g.version.clone().unwrap_or_else(|| "latest".into()),
                    "--secret".into(),
                    g.secret.clone(),
                    "--project".into(),
                    g.project.clone(),
                ],
                &what,
            )?),
            SecretRef::Vault(v) => SecretValue::new(self.run_cli(
                "vault",
                vec![
                    "kv".into(),
                    "get".into(),
                    format!("-field={}", v.field),
                    v.path.clone(),
                ],
                &what,
            )?),
            SecretRef::Sops(s) => {
                let file = crate::util::normalize_path(&self.base_dir.join(&s.file));
                let extract = if s.key.starts_with('[') {
                    s.key.clone()
                } else {
                    s.key
                        .split('.')
                        .map(|p| format!("[\"{p}\"]"))
                        .collect::<String>()
                };
                SecretValue::new(self.run_cli(
                    "sops",
                    vec![
                        "-d".into(),
                        "--extract".into(),
                        extract,
                        file.display().to_string(),
                    ],
                    &what,
                )?)
            }
        };
        if value.expose().is_empty() {
            return Err(BastionError::usage("BST-6107", format!("{what} is empty")));
        }
        if value.expose().contains('\n') && !value.expose().contains("PRIVATE KEY") {
            return Err(BastionError::usage(
                "BST-6108",
                format!("{what} contains a newline"),
            ));
        }
        self.redactor.add_secret(&value);
        if name == crate::secretplan::NEXUS_SECRET_KEY && value.expose().chars().count() < 32 {
            // The length only, never the value.
            return Err(BastionError::usage(
                "BST-6112",
                format!(
                    "{what} is too short for NEXUS_SECRET_KEY: Ferrum Nexus requires at least 32 characters (got {})",
                    value.expose().chars().count()
                ),
            )
            .with_hint(nexus_key_length_hint()));
        }
        if name == crate::secretplan::FOUNDRY_OIDC_COOKIE_SECRET
            && !crate::secretplan::oauth2_proxy_cookie_secret_ok(value.expose())
        {
            // The length only, never the value.
            return Err(BastionError::usage(
                "BST-6112",
                format!(
                    "{what} is not a valid oauth2-proxy cookie secret: oauth2-proxy needs 16, 24 or 32 bytes (raw, or after base64url decoding) and this value gives {} bytes",
                    crate::secretplan::oauth2_proxy_cookie_secret_len(value.expose())
                ),
            )
            .with_hint(format!(
                "use `openssl rand -base64 32 | tr -- '+/' '-_'`, or `generate: {{}}` ({} characters); a value generated earlier is kept in .bastion/secrets/<stack>/<env>/generated.env: delete its {} line and the ferrum-foundry-oauth2-proxy Secret to generate a new one (users sign in again)",
                crate::secretplan::FOUNDRY_OIDC_COOKIE_LENGTH,
                crate::secretplan::FOUNDRY_OIDC_COOKIE_SECRET
            )));
        }
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_string(), value.clone());
        Ok(value)
    }

    /// Resolve a `spec.secrets` entry by name.
    pub fn secret(&self, eff: &Effective, name: &str) -> Result<SecretValue> {
        let r = eff.secrets.get(name).ok_or_else(|| {
            BastionError::usage(
                "BST-3040",
                format!("spec.secrets.{name} is required but not declared"),
            )
        })?;
        self.resolve(name, r)
    }

    /// Optional `spec.secrets` entry.
    pub fn optional(&self, eff: &Effective, name: &str) -> Result<Option<SecretValue>> {
        match eff.secrets.get(name) {
            Some(r) => self.resolve(name, r).map(Some),
            None => Ok(None),
        }
    }

    /// A referenced database `url` secretRef.
    pub fn database_url(&self, eff: &Effective, db_key: &str) -> Result<SecretValue> {
        let r = eff
            .databases
            .get(db_key)
            .and_then(|d| d.url.as_ref())
            .ok_or_else(|| {
                BastionError::usage(
                    "BST-3040",
                    format!("spec.databases.{db_key}.url is required"),
                )
            })?;
        self.resolve(&format!("databases.{db_key}.url"), r)
    }

    /// An internal generated value (not declared in the stack).
    pub fn internal(&self, name: &str) -> Result<SecretValue> {
        let v = self.store.get_or_create(name, DEFAULT_LENGTH)?;
        self.redactor.add_secret(&v);
        Ok(v)
    }
}

/// One `KEY=value` line of a compose env file. Values that are not plain are single-quoted
/// (literal, no interpolation); PEM blocks are double-quoted with `\n` escapes (Compose expands
/// them to newlines); other values containing a quote or newline are refused.
pub fn env_file_line(key: &str, value: &str) -> Result<String> {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_.:/@%+=,?&".contains(c))
    {
        return Ok(format!("{key}={value}\n"));
    }
    if value.starts_with("-----BEGIN ")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-+/= \n".contains(c))
    {
        return Ok(format!("{key}=\"{}\"\n", value.replace('\n', "\\n")));
    }
    if value.contains('\'') || value.contains('\n') {
        return Err(BastionError::usage(
            "BST-6109",
            format!(
                "the value for {key} contains a quote or newline and cannot be written to a compose env file"
            ),
        ));
    }
    Ok(format!("{key}='{value}'\n"))
}

/// Write `name` (`KEY=value` lines) into `dir` with mode 0600 (directory 0700).
pub fn write_env_file(dir: &Path, name: &str, entries: &[(&str, SecretValue)]) -> Result<PathBuf> {
    create_dir_mode(dir, 0o700)?;
    let mut body = String::from(
        "# Written by ferrum-bastion. Secret values: never commit or share this file.\n",
    );
    for (k, v) in entries {
        body.push_str(&env_file_line(k, v.expose())?);
    }
    let p = dir.join(name);
    write_atomic(&p, body.as_bytes(), Some(0o600))?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AwsRef, GenerateSpec, VaultRef};
    use crate::runner::FakeRunner;

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    /// The state in between two generations: a stored certificate is never next to a key that was
    /// written after it, so a run cut off there leaves no pair that does not match.
    #[test]
    fn the_certificate_of_a_lost_key_is_gone_before_the_new_key_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path().join("secrets"));
        let pair = || store.get_or_create_tls("cp", "cp", &["cp.example.com".to_string()]);
        let first = pair().unwrap();
        assert_eq!(pair().unwrap(), first, "a complete pair is kept");
        let (crt, key) = (store.dir.join("cp.crt"), store.dir.join("cp.key"));
        // The write of the new key fails.
        std::fs::remove_file(&key).unwrap();
        std::fs::create_dir(&key).unwrap();
        pair().unwrap_err();
        assert!(!crt.exists());
        std::fs::remove_dir(&key).unwrap();
        let second = pair().unwrap();
        assert_ne!(second.0, first.0);
        assert_ne!(second.1, first.1);
        assert_eq!(pair().unwrap(), second);
    }

    #[test]
    fn generated_values_persist_with_strict_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("secrets/s/dev");
        let fake = FakeRunner::new();
        let r = Resolver::new(&fake, Redactor::new(), dir.path(), &store_dir);
        let a = r
            .resolve(
                "edgeAdminJwt",
                &SecretRef::Generate(GenerateSpec { length: Some(40) }),
            )
            .unwrap();
        assert_eq!(a.expose().len(), 40);
        let r2 = Resolver::new(&fake, Redactor::new(), dir.path(), &store_dir);
        let b = r2
            .resolve(
                "edgeAdminJwt",
                &SecretRef::Generate(GenerateSpec::default()),
            )
            .unwrap();
        assert_eq!(a, b, "generated values are reused");
        // The oauth2-proxy cookie secret defaults to a length oauth2-proxy accepts.
        let c = r
            .resolve(
                crate::secretplan::FOUNDRY_OIDC_COOKIE_SECRET,
                &SecretRef::Generate(GenerateSpec::default()),
            )
            .unwrap();
        assert_eq!(
            c.expose().len(),
            crate::secretplan::FOUNDRY_OIDC_COOKIE_LENGTH
        );
        assert!(crate::secretplan::oauth2_proxy_cookie_secret_ok(c.expose()));
        #[cfg(unix)]
        {
            assert_eq!(mode(&store_dir), 0o700);
            assert_eq!(mode(&store_dir.join(GENERATED_FILE)), 0o600);
        }
        assert_eq!(r.redactor.redact(a.expose()), crate::redact::REDACTED);
        assert!(fake.calls().is_empty());
    }

    #[test]
    fn cloud_backends_use_their_clis_and_never_put_values_in_argv() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeRunner::new();
        fake.ok(
            &["aws", "secretsmanager"],
            "{\"jwt\":\"aws-secret-value-1234\"}\n",
        );
        fake.ok(&["vault", "kv", "get"], "vault-secret-value-1234\n");
        fake.ok(&["az", "keyvault"], "azure-secret-value-1234\n");
        fake.ok(&["gcloud", "secrets"], "gcp-secret-value-1234\n");
        fake.ok(&["sops", "-d"], "sops-secret-value-1234\n");
        let r = Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"));
        let aws = SecretRef::Aws(AwsRef {
            secret_id: "prod/ferrum".into(),
            json_key: Some("jwt".into()),
            region: Some("eu-west-1".into()),
        });
        assert_eq!(
            r.resolve("a", &aws).unwrap().expose(),
            "aws-secret-value-1234"
        );
        let vault = SecretRef::Vault(VaultRef {
            path: "secret/ferrum".into(),
            field: "jwt".into(),
        });
        assert_eq!(
            r.resolve("v", &vault).unwrap().expose(),
            "vault-secret-value-1234"
        );
        let az = SecretRef::Azure(crate::model::AzureRef {
            vault_name: "kv".into(),
            secret_name: "jwt".into(),
        });
        assert_eq!(
            r.resolve("z", &az).unwrap().expose(),
            "azure-secret-value-1234"
        );
        let gcp = SecretRef::Gcp(crate::model::GcpRef {
            project: "p".into(),
            secret: "s".into(),
            version: None,
        });
        assert_eq!(
            r.resolve("g", &gcp).unwrap().expose(),
            "gcp-secret-value-1234"
        );
        let sops = SecretRef::Sops(crate::model::SopsRef {
            file: "secrets.enc.yaml".into(),
            key: "edge.jwt".into(),
        });
        assert_eq!(
            r.resolve("o", &sops).unwrap().expose(),
            "sops-secret-value-1234"
        );
        let lines = fake.lines();
        assert!(
            lines[0].starts_with("aws secretsmanager get-secret-value --secret-id prod/ferrum"),
            "{lines:?}"
        );
        assert!(lines[0].contains("--region eu-west-1"));
        assert_eq!(lines[1], "vault kv get -field=jwt secret/ferrum");
        assert!(lines[2].starts_with("az keyvault secret show --vault-name kv --name jwt"));
        assert!(
            lines[3].starts_with("gcloud secrets versions access latest --secret s --project p")
        );
        assert!(
            lines[4].contains("--extract '[\"edge\"][\"jwt\"]'"),
            "{}",
            lines[4]
        );
        for l in &lines {
            assert!(!l.contains("-value-1234"), "value leaked into argv: {l}");
        }
        assert!(fake.calls().iter().all(|c| c.sensitive_stdout));
    }

    #[test]
    fn an_aws_json_key_must_hold_a_string() {
        let dir = tempfile::tempdir().unwrap();
        let aws = SecretRef::Aws(AwsRef {
            secret_id: "prod/ferrum".into(),
            json_key: Some("jwt".into()),
            region: None,
        });
        for (secret, why) in [
            ("no json", "is not JSON"),
            ("{\"other\": \"value\"}", "'jwt' not found"),
            ("{\"jwt\": 12345}", "not a string"),
        ] {
            let fake = FakeRunner::new();
            fake.ok(&["aws", "secretsmanager"], secret);
            let r = Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"));
            let e = r.resolve("a", &aws).unwrap_err();
            assert_eq!(e.code, "BST-6106", "{secret}");
            assert!(e.message.contains(why), "{}", e.message);
        }
    }

    #[test]
    fn missing_cli_is_exit_6_and_failures_are_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeRunner::new();
        fake.missing("vault");
        let r = Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"));
        let vault = SecretRef::Vault(VaultRef {
            path: "p".into(),
            field: "f".into(),
        });
        assert_eq!(
            r.resolve("v", &vault).unwrap_err().exit,
            Exit::MissingDependency
        );
        r.redactor.add("leaky-value-123456");
        fake.fail(&["aws"], 254, "denied for leaky-value-123456");
        let aws = SecretRef::Aws(AwsRef {
            secret_id: "x".into(),
            json_key: None,
            region: None,
        });
        let e = r.resolve("a", &aws).unwrap_err();
        assert!(!e.message.contains("leaky-value"), "{}", e.message);
        assert!(e.message.contains(crate::redact::REDACTED));
    }

    #[test]
    fn env_and_file_refs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("jwt.txt"), "file-secret-value-1\n").unwrap();
        let fake = FakeRunner::new();
        let r = Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"));
        assert_eq!(
            r.resolve("f", &SecretRef::File("jwt.txt".into()))
                .unwrap()
                .expose(),
            "file-secret-value-1"
        );
        let e = r
            .resolve("e", &SecretRef::Env("BASTION_TEST_SURELY_UNSET_VAR".into()))
            .unwrap_err();
        assert_eq!(e.code, "BST-6103");
        let k = SecretRef::Kubernetes(crate::model::KubernetesRef {
            name: "n".into(),
            key: "k".into(),
        });
        assert_eq!(r.resolve("k", &k).unwrap_err().code, "BST-6105");
    }

    #[test]
    fn oauth2_proxy_cookie_secret_is_checked_without_printing_it() {
        let dir = tempfile::tempdir().unwrap();
        let bad = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKL"; // 48 characters
        std::fs::write(dir.path().join("cookie.txt"), format!("{bad}\n")).unwrap();
        std::fs::write(
            dir.path().join("good.txt"),
            "0123456789abcdef0123456789abcdef\n",
        )
        .unwrap();
        let fake = FakeRunner::new();
        let r = Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"));
        let name = crate::secretplan::FOUNDRY_OIDC_COOKIE_SECRET;
        let e = r
            .resolve(name, &SecretRef::File("cookie.txt".into()))
            .unwrap_err();
        assert_eq!(e.code, "BST-6112");
        assert!(e.message.contains("48 bytes"), "{}", e.message);
        assert!(!e.message.contains(bad));
        assert!(!format!("{:?}", e.hint).contains(bad));
        let r = Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"));
        assert!(r.resolve(name, &SecretRef::File("good.txt".into())).is_ok());
        // Other secrets keep the generic rules.
        assert!(
            r.resolve("x", &SecretRef::File("cookie.txt".into()))
                .is_ok()
        );
    }

    #[test]
    fn short_nexus_key_hint_names_the_generated_length() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("key.txt"), "too-short-key-123\n").unwrap();
        let fake = FakeRunner::new();
        let r = Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"));
        let name = crate::secretplan::NEXUS_SECRET_KEY;
        let resolved = r
            .resolve(name, &SecretRef::File("key.txt".into()))
            .unwrap_err();
        let checked =
            crate::exec::validate_nexus_key_length("key", "too-short-key-123").unwrap_err();
        let generated = r
            .resolve(
                name,
                &SecretRef::Generate(crate::model::GenerateSpec { length: None }),
            )
            .unwrap();
        let length = generated.expose().chars().count();
        assert_eq!(length, DEFAULT_LENGTH);
        for e in [resolved, checked] {
            assert_eq!(e.code, "BST-6112");
            let hint = format!("{:?}", e.hint);
            assert!(
                hint.contains(&format!("generates {length} characters")),
                "{hint}"
            );
        }
    }

    #[test]
    fn env_files_are_private_and_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("secrets");
        let p = write_env_file(
            &d,
            "edge.env",
            &[
                ("A", SecretValue::new("plain-value")),
                ("B", SecretValue::new("has space$")),
            ],
        )
        .unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("A=plain-value\n"));
        assert!(text.contains("B='has space$'\n"));
        #[cfg(unix)]
        {
            assert_eq!(mode(&d), 0o700);
            assert_eq!(mode(&p), 0o600);
        }
        assert!(env_file_line("C", "it's").is_err());
    }

    #[test]
    fn a_value_that_is_empty_or_spans_lines_is_refused_without_showing_it() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeRunner::new();
        let resolve = |name: &str, text: &str| {
            std::fs::write(dir.path().join("value.txt"), text).unwrap();
            Resolver::new(&fake, Redactor::new(), dir.path(), &dir.path().join("s"))
                .resolve(name, &SecretRef::File("value.txt".into()))
        };
        for (text, code) in [
            ("", "BST-6107"),
            ("\r\n", "BST-6107"),
            // The second line would become a setting of its own in an env file.
            ("first-secret-line\nFERRUM_MODE=database\n", "BST-6108"),
        ] {
            let e = resolve("edgeAdminJwt", text).unwrap_err();
            assert_eq!(e.code, code, "{text:?}");
            assert!(e.message.contains("edgeAdminJwt"), "{}", e.message);
            assert!(!e.message.contains("first-secret"), "{}", e.message);
        }
        // The key of a certificate has more than one line.
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----"; // gitleaks:allow (test stand-in, not a key)
        let key = resolve("products.edge.frontendTls.keyFile", &format!("{pem}\n"));
        assert_eq!(key.unwrap().expose(), pem);
    }

    #[test]
    fn no_value_can_add_a_line_to_an_env_file() {
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIB+/=\n-----END PRIVATE KEY-----\n"; // gitleaks:allow (test stand-in, not a key)
        assert_eq!(
            env_file_line("K", pem).unwrap(),
            "K=\"-----BEGIN PRIVATE KEY-----\\nMIIB+/=\\n-----END PRIVATE KEY-----\\n\"\n" // gitleaks:allow (test stand-in, not a key)
        );
        for value in [
            "a\nFERRUM_MODE=database",
            // It looks like a PEM block, and would end the double quotes or be interpolated.
            "-----BEGIN PRIVATE KEY-----\n\"\nFERRUM_MODE=database",
            "-----BEGIN PRIVATE KEY-----\n$HOME",
        ] {
            let e = env_file_line("K", value).unwrap_err();
            assert_eq!(e.code, "BST-6109", "{value:?}");
            assert!(!e.message.contains("BEGIN"), "{}", e.message);
        }
        // Compose does not interpolate between single quotes.
        assert_eq!(env_file_line("K", "a$HOME#b").unwrap(), "K='a$HOME#b'\n");
    }

    #[test]
    fn a_certificate_without_its_key_is_generated_again_as_a_pair() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path().join("secrets"));
        let pair = || {
            let sans = ["cp.example.com".to_string()];
            store.get_or_create_tls("cp", "cp", &sans).unwrap()
        };
        let first = pair();
        assert_eq!(pair(), first, "a complete pair is reused");
        // A run that was cut off between the two files left only one of them.
        for lost in ["cp.key", "cp.crt"] {
            let before = pair();
            std::fs::remove_file(store.dir.join(lost)).unwrap();
            let after = pair();
            assert_ne!(after.0, before.0, "{lost}: the certificate of a lost pair");
            assert_ne!(after.1, before.1, "{lost}: the key of a lost pair");
            assert_eq!(pair(), after, "{lost}: the new pair is stored");
            #[cfg(unix)]
            for file in ["cp.key", "cp.crt"] {
                assert_eq!(mode(&store.dir.join(file)), 0o600, "{file}");
            }
        }
    }
}
