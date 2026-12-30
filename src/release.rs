use crate::{
    download,
    pipeline::{Job, Preparation},
    progress::log,
    source::Index,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::{collections::BTreeMap, fs, path::Path, process::Command};

const INFO_REPOSITORY: &str = "FinnHornhoover/FFInfoPacks";

#[derive(Clone, Deserialize)]
pub struct Build {
    #[serde(default)]
    pub revision: u32,
    #[serde(default)]
    pub nickname: Option<String>,
    pub url: Option<String>,
    #[serde(rename = "api-url")]
    pub api_url: Option<String>,
}

impl Build {
    pub fn zip_name(&self, name: &str) -> String {
        format!(
            "{name}_r{}{}.zip",
            self.revision,
            self.nickname
                .as_ref()
                .map(|n| format!("_{n}"))
                .unwrap_or_default()
        )
    }
}

#[derive(Deserialize)]
struct Config {
    config: BTreeMap<String, Build>,
}

fn gh(args: &[&str]) -> Result<String> {
    let output = Command::new("gh")
        .args(args)
        .output()
        .context("Cannot run GitHub CLI")?;

    ensure!(
        output.status.success(),
        "gh {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );

    Ok(String::from_utf8(output.stdout)?)
}

fn api(path: &str, missing_ok: bool) -> Result<Option<Value>> {
    let output = Command::new("gh").args(["api", path]).output()?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        if missing_ok && error.contains("HTTP 404") {
            return Ok(None);
        }
        bail!("GitHub API {path}: {error}");
    }

    Ok(Some(serde_json::from_slice(&output.stdout)?))
}

fn assets(release: &Value) -> BTreeMap<String, String> {
    release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|asset| {
            Some((
                asset["name"].as_str()?.to_owned(),
                asset["browser_download_url"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
            ))
        })
        .collect()
}

async fn matches(
    client: &reqwest::Client,
    release: &Value,
    names: &BTreeMap<String, String>,
) -> Result<bool> {
    if release["draft"] != false {
        return Ok(false);
    }
    let released = assets(release);
    let Some(url) = released.get("sources.json") else {
        return Ok(false);
    };
    let index: Index = serde_json::from_value(download::json(client, url).await?)?;
    Ok(index.format_version == crate::FORMAT_VERSION
        && index.builds.len() == names.len()
        && index.builds.iter().all(|(build, record)| {
            let entry = Build {
                revision: record.revision,
                nickname: record.nickname.clone(),
                url: None,
                api_url: None,
            };
            !record.url.is_empty() && names.contains_key(&entry.zip_name(build))
        }))
}

fn fixed_zip(name: &str) -> bool {
    name.strip_suffix(".zip")
        .and_then(|stem| stem.split_once("_r"))
        .is_some_and(|(build, _)| build.ends_with("-fixed"))
}

fn remove_fixed(repository: &str, tag: &str, release: &Value) -> Result<()> {
    for name in assets(release).keys().filter(|name| fixed_zip(name)) {
        log(
            tag,
            "release/cleanup",
            format!("removing fixed archive {name}"),
        );
        gh(&[
            "release",
            "delete-asset",
            tag,
            name,
            "--repo",
            repository,
            "--yes",
        ])?;
    }
    Ok(())
}

pub async fn run() -> Result<()> {
    log(
        "release",
        "discover",
        "reading the latest FFInfoPacks release",
    );

    let repository = std::env::var("GITHUB_REPOSITORY").context("GITHUB_REPOSITORY is required")?;
    let info = api(&format!("repos/{INFO_REPOSITORY}/releases/latest"), false)?.unwrap();
    let tag = info["tag_name"]
        .as_str()
        .context("InfoPacks release has no tag")?;
    let names: BTreeMap<_, _> = assets(&info)
        .into_iter()
        .filter(|(name, _)| name.ends_with(".zip") && !fixed_zip(name))
        .collect();

    ensure!(
        !names.is_empty(),
        "FFInfoPacks {tag} has no nonfixed build ZIPs"
    );

    let client = download::client()?;
    let existing = api(&format!("repos/{repository}/releases/tags/{tag}"), true)?;
    if let Some(release) = &existing {
        if matches(&client, release, &names).await? {
            remove_fixed(&repository, tag, release)?;
            log(
                tag,
                "release",
                format!(
                    "already matches FFInfoPacks and format {}; skipping builds",
                    crate::FORMAT_VERSION
                ),
            );
            return Ok(());
        }
    }

    let config = gh(&[
        "api",
        &format!("repos/{INFO_REPOSITORY}/contents/config/build-config.yml"),
        "-H",
        "Accept: application/vnd.github.raw+json",
    ])?;
    let current: Config = serde_yaml::from_str(&config)?;
    let mut builds = BTreeMap::new();
    for name in names.keys() {
        let (build, version) = name
            .trim_end_matches(".zip")
            .split_once("_r")
            .context("Invalid InfoPacks ZIP filename")?;
        let (revision, nickname) = version
            .split_once('_')
            .map(|(r, n)| (r, Some(n.to_owned())))
            .unwrap_or((version, None));
        let mut entry = current
            .config
            .get(build)
            .with_context(|| format!("Build {build} absent from InfoPacks config"))?
            .clone();
        entry.revision = revision.parse()?;
        entry.nickname = nickname;
        builds.insert(build.to_owned(), entry);
    }

    let notes = format!(
        "3D assets for [FFInfoPacks {tag}]({}).\n\nObject pack format: {}\n\nFixed InfoPacks builds use the corresponding nonfixed object pack. See sources.json for every build’s archive URL; unchanged archives stay in their original release.",
        info["html_url"].as_str().unwrap_or(""),
        crate::FORMAT_VERSION
    );
    if existing.is_none() {
        gh(&[
            "release",
            "create",
            tag,
            "--repo",
            &repository,
            "--draft",
            "--target",
            &std::env::var("GITHUB_SHA").context("GITHUB_SHA is required")?,
            "--title",
            info["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(tag),
            "--notes",
            &notes,
        ])?;
    }

    let released = api(&format!("repos/{repository}/releases/latest"), true)?;
    let released_assets = released.as_ref().map(assets).unwrap_or_default();
    let previous = if let Some(url) = released_assets.get("sources.json") {
        let index: Index = serde_json::from_value(download::json(&client, url).await?)?;
        if index.format_version == crate::FORMAT_VERSION {
            index
                .builds
                .into_iter()
                .filter_map(|(name, mut record)| {
                    // Older catalogs only named an asset in their own release.
                    if record.url.is_empty() {
                        record.url = released_assets.get(&record.archive)?.clone();
                        let asset = released.as_ref()?["assets"]
                            .as_array()?
                            .iter()
                            .find(|asset| asset["name"] == record.archive)?;
                        record.bytes = asset["size"].as_u64()?;
                        record.sha256 = asset["digest"]
                            .as_str()
                            .and_then(|digest| digest.strip_prefix("sha256:"))
                            .map(str::to_owned);
                    }
                    Some((name, record))
                })
                .collect()
        } else {
            BTreeMap::new()
        }
    } else {
        BTreeMap::new()
    };
    let mut sources = Index {
        format_version: crate::FORMAT_VERSION,
        builds: BTreeMap::new(),
    };

    log(
        tag,
        "release",
        format!(
            "{} nonfixed builds; preparing at most one ahead",
            builds.len()
        ),
    );

    let mut jobs = builds.into_iter().map(|(name, entry)| {
        let previous = previous.get(&name).cloned();
        Job {
            name,
            entry,
            previous,
        }
    });
    let mut pending = jobs
        .next()
        .map(|job| Preparation::start(job, client.clone()));

    while let Some(current) = pending.take() {
        let prepared = current.finish().await?;
        pending = jobs
            .next()
            .map(|job| Preparation::start(job, client.clone()));

        let mut completed = prepared.finish().await?;

        if let Some(archive) = &completed.archive {
            log(
                &completed.name,
                "upload",
                format!("started; {}", completed.source.archive),
            );
            gh(&[
                "release",
                "upload",
                tag,
                "--repo",
                &repository,
                "--clobber",
                &archive.to_string_lossy(),
            ])
            .with_context(|| format!("[{}] [upload] failed", completed.name))?;
            let mut file = fs::File::open(archive)?;
            let mut digest = Sha256::new();
            let mut buffer = vec![0; 128 * 1024];
            loop {
                let size = file.read(&mut buffer)?;
                if size == 0 {
                    break;
                }
                digest.update(&buffer[..size]);
            }
            completed.source.sha256 = Some(hex::encode(digest.finalize()));
            completed.source.bytes = file.metadata()?.len();
            completed.source.url = format!(
                "https://github.com/{repository}/releases/download/{tag}/{}",
                completed.source.archive,
            );
            log(&completed.name, "upload", "complete");
            fs::remove_dir_all(archive.parent().unwrap())?;
        }
        sources
            .builds
            .insert(completed.name.clone(), completed.source);
        log(
            &completed.name,
            "build",
            format!(
                "complete; {:.1}s including preparation and queue time",
                completed.started.elapsed().as_secs_f64()
            ),
        );
    }

    let index = Path::new("artifacts/sources.json");
    fs::create_dir_all(index.parent().unwrap())?;
    fs::write(index, serde_json::to_vec_pretty(&sources)?)?;
    log(tag, "release/sources", "uploading source fingerprints");
    gh(&[
        "release",
        "upload",
        tag,
        "--repo",
        &repository,
        "--clobber",
        &index.to_string_lossy(),
    ])?;
    fs::remove_file(index)?;

    if let Some(existing) = existing {
        remove_fixed(&repository, tag, &existing)?;
    }

    let links = sources
        .builds
        .iter()
        .map(|(build, record)| {
            format!(
                "- `{build}` r{}: [{}]({})",
                record.revision, record.archive, record.url
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let notes = format!("{notes}\n\n{links}");

    log(tag, "release", "publishing");
    gh(&[
        "release",
        "edit",
        tag,
        "--repo",
        &repository,
        "--draft=false",
        "--latest",
        "--notes",
        &notes,
    ])?;
    log(tag, "release", "published");
    Ok(())
}
