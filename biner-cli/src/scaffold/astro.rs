use super::{Args, Tree, approved, conflict, input};
use crate::{
    config::{InitialApp, Service},
    deploy,
    operation::{Deadline, Failed, Outcome},
    plan,
    providers::cloudflare::hostname,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fs, path::Path};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Copy {
    heading: String,
    description: String,
    paragraphs: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Content {
    schema_version: u8,
    origin: String,
    contact_email: String,
    landing: Copy,
    privacy: Copy,
    support: Copy,
    not_found: Copy,
    terms: Option<Copy>,
    eula_url: Option<String>,
    cloudflare: Option<Worker>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    name: String,
    compatibility_date: String,
}

#[derive(Serialize)]
pub(super) struct State {
    content: &'static str,
    npm_lock: &'static str,
    cloudflare: &'static str,
    pub blockers: Vec<&'static str>,
}

impl State {
    pub fn mark_created(&mut self) {
        if self.content == "PLANNED" {
            self.content = "GENERATED_UNVERIFIED";
        }
        if self.cloudflare == "PLANNED" {
            self.cloudflare = "GENERATED_UNVERIFIED";
        }
    }
}

pub(super) struct Site {
    enabled: bool,
    legacy: bool,
    cloudflare_enabled: bool,
    content: Option<Content>,
    lock: Option<String>,
}

fn incomplete() -> Failed {
    Failed::blocked(
        "scaffold_astro_content",
        "Provide schema_version 1 and approved HTTPS origin, public contact, real landing/privacy/support/404 copy, and the approved EULA if applicable. No site content was generated.",
    )
}

fn copy_present(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 16_384 && !value.chars().any(char::is_control)
}

fn https_origin(value: &str) -> Option<&str> {
    value.strip_prefix("https://").filter(|host| hostname(host))
}

impl Content {
    fn eula(&self) -> Option<String> {
        self.terms
            .as_ref()
            .map(|_| format!("{}/terms/", self.origin))
            .or_else(|| self.eula_url.clone())
    }

    fn validate(&self, cloudflare_enabled: bool) -> Outcome {
        let Some(host) = https_origin(&self.origin) else {
            return Err(incomplete());
        };
        let valid_email = self
            .contact_email
            .split_once('@')
            .is_some_and(|(local, domain)| {
                !local.is_empty()
                    && local.len() <= 64
                    && local
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
                    && hostname(domain)
            });
        if self.schema_version != 1 || !valid_email {
            return Err(incomplete());
        }
        if self.terms.is_some() && self.eula_url.is_some()
            || self.eula_url.as_deref().is_some_and(|url| {
                let ext = url
                    .strip_prefix("https://")
                    .and_then(|s| s.split('/').next());
                ext.is_none_or(|h| !hostname(h) || h == host)
                    || !url
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b":/-._~%".contains(&b))
            })
        {
            return Err(incomplete());
        }
        for page in [&self.landing, &self.privacy, &self.support, &self.not_found]
            .into_iter()
            .chain(self.terms.iter())
        {
            if !copy_present(&page.heading)
                || !copy_present(&page.description)
                || page.paragraphs.is_empty()
                || page.paragraphs.len() > 100
                || !page.paragraphs.iter().all(|p| copy_present(p))
            {
                return Err(incomplete());
            }
        }
        if let Some(worker) = &self.cloudflare
            && (!cloudflare_enabled
                || worker.name.is_empty()
                || worker.name.len() > 63
                || worker.name.starts_with('-')
                || worker.name.ends_with('-')
                || !worker
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || !date(&worker.compatibility_date))
        {
            return Err(Failed::new(
                "scaffold_cloudflare_config",
                "Select the Cloudflare integration and supply the explicitly approved Worker name and compatibility date.",
            ));
        }
        Ok(())
    }
}

fn date(date: &str) -> bool {
    if date.len() != 10
        || !date.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 4 | 7) {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let [Ok(year), Ok(month), Ok(day)] = [
        date[0..4].parse::<u16>(),
        date[5..7].parse(),
        date[8..10].parse(),
    ] else {
        return false;
    };
    let limit = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || year % 4 == 0 && year % 100 != 0 => 29,
        2 => 28,
        _ => 0,
    };
    (1..=limit).contains(&day) && year >= 2000
}

impl Site {
    pub fn load(args: &Args, cwd: &Path, root: &Path) -> Outcome<Self> {
        let cloudflare_enabled = args.identity.integration.contains(&Service::Cloudflare);
        let content = args
            .astro_content
            .as_ref()
            .map(|path| -> Outcome<Content> {
                let text = input(cwd, root, path, 256 * 1024)?;
                let data: Content = serde_json::from_str(&text).map_err(|_| incomplete())?;
                data.validate(cloudflare_enabled)?;
                Ok(data)
            })
            .transpose()?;
        let lock = args
            .astro_lock
            .as_ref()
            .map(|path| input(cwd, root, path, 4 * 1024 * 1024))
            .transpose()?;
        Ok(Self {
            enabled: args.astro,
            legacy: args.template_version == "1",
            cloudflare_enabled,
            content,
            lock,
        })
    }

    pub fn has_content(&self) -> bool {
        self.content.is_some()
    }

    pub fn bind(&self, app: &mut toml::Table, can_set: bool) -> Outcome {
        if let Some(content) = &self.content {
            approved(app, can_set, "website_url", &content.origin)?;
            approved(app, can_set, "public_contact_email", &content.contact_email)?;
            if let Some(worker) = &content.cloudflare {
                approved(app, can_set, "cloudflare_worker_name", &worker.name)?;
            }
        }
        Ok(())
    }

    pub fn automation(&self, mut text: String) -> String {
        if let Some(content) = &self.content {
            if let Some(eula) = content.eula() {
                text.push_str(&format!("\n[metadata]\neula_url = {eula:?}\n"));
            }
            if content.cloudflare.is_some() {
                text.push_str("\n[deploy]\nenvironment = \"production\"\n");
            }
        }
        text
    }

    pub fn check_automation(&self, spec: &plan::Spec) -> Outcome {
        if let Some(content) = &self.content
            && (spec.metadata.eula_url != content.eula()
                || content.cloudflare.is_some()
                    && spec.deploy.environment.as_deref() != Some("production"))
        {
            return Err(conflict());
        }
        Ok(())
    }

    pub fn generate(
        mut self,
        tree: &mut Tree,
        app: &InitialApp,
        deadline: Deadline,
    ) -> Outcome<Option<State>> {
        if !self.enabled {
            return Ok(None);
        }
        let worker = self.content.as_ref().and_then(|c| c.cloudflare.as_ref());
        let mut package = json!({"name":app.slug,"private":true,"scripts":{"build":"astro build"},"engines":{"node":">=22.23.4"},"dependencies":{"astro":"7.5.0"}});
        if worker.is_some() {
            package["devDependencies"] = json!({"cf":"1.1.0"});
        }
        let package = format!("{package:#}\n");
        let mut blockers = Vec::new();
        let has_lock = self.lock.is_some();
        if let Some(lock) = self.lock.take() {
            // Reuse the production lock parser against only Biner-generated package metadata and the approved lock.
            let tmp = tempfile::tempdir()?;
            let package_path = tmp.path().join("package.json");
            fs::write(&package_path, &package)?;
            fs::write(tmp.path().join("package-lock.json"), &lock)?;
            deploy::check_package_lock(tmp.path(), deadline, |path| {
                deploy::parse_package_json(if path == package_path {
                    package.as_bytes()
                } else {
                    lock.as_bytes()
                })
            })?;
            tree.file("website/package-lock.json", lock)?;
            blockers.push("Restore the approved locked Astro dependencies separately before deploy --build-only.");
        } else {
            blockers.push("Approved npm v3 lock and installed Astro dependencies are missing; production export is not ready.");
        }
        tree.file("website/package.json", package)?;
        if self.legacy {
            tree.file("website/src/pages/index.astro", format!("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\" /><title>{}</title></head><body></body></html>\n", app.name))?;
            blockers.push("Approved landing, privacy, support and 404 content is missing.");
        } else if let Some(content) = &self.content {
            render(tree, app, content)?;
        } else {
            tree.file("website/astro.config.mjs", "throw new Error('Approved landing, privacy, support and 404 content is missing; this foundation cannot be exported.');\n")?;
            blockers.push("Approved landing, privacy, support and 404 content is missing; production export is blocked.");
        }
        if let Some(worker) = worker {
            let content = self.content.as_ref().ok_or_else(incomplete)?;
            let host = https_origin(&content.origin).ok_or_else(incomplete)?;
            tree.file("website/cloudflare.config.ts", format!("import {{ defineConfig }} from 'cf/config';\n\nexport default defineConfig({{\n  worker: {{\n    name: '{}',\n    compatibilityDate: '{}',\n    domains: ['{host}'],\n    workersDev: false,\n    assets: {{ htmlHandling: 'force-trailing-slash', notFoundHandling: '404-page' }}\n  }}\n}});\n", worker.name, worker.compatibility_date))?;
            blockers.push("Verify the exact Cloudflare account, zone and Worker binding before any deployment.");
        } else if self.cloudflare_enabled {
            blockers.push("Approved Cloudflare Worker name and compatibility date are missing; deployment is blocked.");
        }
        Ok(Some(State {
            content: if self.has_content() {
                "PLANNED"
            } else {
                "MISSING"
            },
            npm_lock: if has_lock { "VALIDATED" } else { "MISSING" },
            cloudflare: if worker.is_some() {
                "PLANNED"
            } else if self.cloudflare_enabled {
                "MISSING"
            } else {
                "NOT_SELECTED"
            },
            blockers,
        }))
    }
}

fn render(tree: &mut Tree, app: &InitialApp, content: &Content) -> Outcome {
    let base = &content.origin;
    tree.file("website/astro.config.mjs", format!("import {{ defineConfig }} from 'astro/config';\n\nexport default defineConfig({{ output: 'static', site: '{base}', trailingSlash: 'always' }});\n"))?;
    let data = json!({"name": app.name,"origin":base,"contact":content.contact_email,"eula":content.eula(),"landing":content.landing,"privacy":content.privacy,"support":content.support,"notFound":content.not_found,"terms":content.terms});
    tree.file("website/src/content.json", format!("{data:#}\n"))?;
    tree.file(
        "website/src/layouts/Page.astro",
        include_str!("site/Page.astro"),
    )?;
    let mut map = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for (page, key, route) in [
        ("index", "landing", "/"),
        ("privacy", "privacy", "/privacy/"),
        ("support", "support", "/support/"),
        ("404", "notFound", ""),
        ("terms", "terms", "/terms/"),
    ] {
        if page == "terms" && content.terms.is_none() {
            continue;
        }
        if !route.is_empty() {
            map.push_str(&format!("  <url><loc>{base}{route}</loc></url>\n"));
        }
        tree.file(&format!("website/src/pages/{page}.astro"), format!("---\nimport Page from '../layouts/Page.astro';\nimport content from '../content.json';\n---\n<Page page={{content.{key}}} route=\"{route}\" />\n"))?;
    }
    map.push_str("</urlset>\n");
    tree.file("website/public/sitemap.xml", map)?;
    tree.file(
        "website/public/robots.txt",
        format!("User-agent: *\nAllow: /\nSitemap: {base}/sitemap.xml\n"),
    )?;
    Ok(())
}
