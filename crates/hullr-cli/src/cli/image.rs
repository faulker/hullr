//! Image command arguments, shared by `hullr X` and `hullr image X`.

use clap::{Args, Subcommand};
use super::{Command, InspectArgs, ListArgs, PruneAllArgs};
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct PullArgs {
    #[arg(long)]
    pub platform: Option<String>,
    /// Only print the image name
    #[arg(short, long)]
    pub quiet: bool,
    pub image: String,
}

#[derive(Args, Debug)]
pub struct PushArgs {
    /// Only print the image name
    #[arg(short, long)]
    pub quiet: bool,
    pub image: String,
}

#[derive(Args, Debug, Default)]
pub struct ImagesArgs {
    /// Accepted for Docker compatibility; hullr keeps no hidden images
    #[arg(short, long)]
    pub all: bool,
    #[command(flatten)]
    pub list: ListArgs,
    /// Only this REPOSITORY[:TAG]
    pub repository: Option<String>,
}

#[derive(Args, Debug)]
pub struct RmiArgs {
    #[arg(short, long)]
    pub force: bool,
    #[arg(required = true)]
    pub images: Vec<String>,
}

#[derive(Args, Debug)]
pub struct TagArgs {
    pub source: String,
    pub target: String,
}

#[derive(Args, Debug)]
pub struct LoginArgs {
    #[arg(short, long)]
    pub username: Option<String>,
    #[arg(short, long)]
    pub password: Option<String>,
    #[arg(long)]
    pub password_stdin: bool,
    /// Defaults to Docker Hub
    pub registry: Option<String>,
}

#[derive(Args, Debug)]
pub struct SearchArgs {
    /// is-official=BOOL or stars=N
    #[arg(short, long)]
    pub filter: Vec<String>,
    /// Go template, `table TEMPLATE` or `json`
    #[arg(long)]
    pub format: Option<String>,
    /// Most results to show (1 to 100)
    #[arg(long, default_value_t = 25, value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: u32,
    /// Do not shorten values
    #[arg(long)]
    pub no_trunc: bool,
    pub term: String,
}

#[derive(Subcommand, Debug)]
pub enum ImageCmd {
    Build(BuildArgs),
    Inspect(InspectArgs),
    #[command(alias = "list")]
    Ls(ImagesArgs),
    /// Remove unused images
    Prune(PruneAllArgs),
    Pull(PullArgs),
    Push(PushArgs),
    #[command(alias = "remove")]
    Rm(RmiArgs),
    Tag(TagArgs),
}

impl ImageCmd {
    /// The top-level command this is another spelling of. `Prune` has none.
    pub fn top_level(self) -> Result<Command, PruneAllArgs> {
        Ok(match self {
            Self::Build(a) => Command::Build(a),
            Self::Inspect(a) => Command::Inspect(InspectArgs { kind: Some("image".into()), ..a }),
            Self::Ls(a) => Command::Images(a),
            Self::Pull(a) => Command::Pull(a),
            Self::Push(a) => Command::Push(a),
            Self::Rm(a) => Command::Rmi(a),
            Self::Tag(a) => Command::Tag(a),
            Self::Prune(a) => return Err(a),
        })
    }
}

#[derive(Subcommand, Debug)]
pub enum BuilderCmd {
    /// Build an image from a Dockerfile
    Build(BuildArgs),
    /// Show the build cache's size
    Du,
    /// Remove the build cache
    Prune {
        /// Accepted for Docker compatibility; the whole cache is always removed
        #[arg(short, long)]
        all: bool,
        /// Do not ask for confirmation
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Args, Debug, Clone)]
pub struct BuildArgs {
    /// name:tag (repeatable)
    #[arg(short, long = "tag")]
    pub tag: Vec<String>,
    /// Dockerfile path (default CONTEXT/Dockerfile)
    #[arg(short, long)]
    pub file: Option<PathBuf>,
    /// KEY=VALUE
    #[arg(long)]
    pub build_arg: Vec<String>,
    #[arg(long)]
    pub target: Option<String>,
    #[arg(long)]
    pub platform: Option<String>,
    #[arg(long)]
    pub no_cache: bool,
    /// Always pull base images
    #[arg(long)]
    pub pull: bool,
    #[arg(long)]
    pub label: Vec<String>,
    /// id=NAME,src=FILE or id=NAME,env=VAR, for RUN --mount=type=secret
    #[arg(long)]
    pub secret: Vec<String>,
    /// default or ID=SOCKET, for RUN --mount=type=ssh
    #[arg(long)]
    pub ssh: Vec<String>,
    /// Grant an entitlement: security.insecure
    #[arg(long, value_parser = ["security.insecure", "network.host"])]
    pub allow: Vec<String>,
    #[arg(default_value = ".")]
    pub context: PathBuf,
}
