//! explore, sniff, probe: raw GATT diagnostics.

use anyhow::{Result, bail};

use crate::cli::{ProbeArgs, SniffArgs};
use crate::{Ctx, Platform};

pub async fn explore<P: Platform>(_ctx: &mut Ctx<'_, P>) -> Result<()> {
    bail!("explore is not implemented yet")
}

pub async fn sniff<P: Platform>(_ctx: &mut Ctx<'_, P>, _args: &SniffArgs) -> Result<()> {
    bail!("sniff is not implemented yet")
}

pub async fn probe<P: Platform>(_ctx: &mut Ctx<'_, P>, _args: &ProbeArgs) -> Result<()> {
    bail!("probe is not implemented yet")
}
