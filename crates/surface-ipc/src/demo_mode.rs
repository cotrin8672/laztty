#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum DemoMode {
    #[default]
    All,
    Webview,
    Kgp,
}
