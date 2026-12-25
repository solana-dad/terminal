//! What the charts keep between runs, in `chart.json` beside `desktop.json`:
//! the style and the indicators for every market (one setup follows the
//! trader from token to token, as TradingView's does), the drawings per
//! market. Written whole, through a file beside it, when a chart's layout
//! changes; read again before each write, so two charts keep each other's
//! markets.

use std::collections::BTreeMap;
use std::path::PathBuf;

use dad_chart::chart::ChartLayout;
use dad_chart::studies::study_store::StudySnapshot;
use dad_chart::types::ChartStyleName;
use dad_desktop_engine::dad_vault::{read_private, write_private};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Saved {
    pub style: Option<ChartStyleName>,
    pub studies: Vec<StudySnapshot>,
    /// Market id → its drawings.
    pub drawings: BTreeMap<String, Vec<serde_json::Value>>,
}

fn path() -> PathBuf {
    dad_desktop_engine::settings_path().with_file_name("chart.json")
}

pub fn load() -> Saved {
    read_private(&path())
}

/// The layout a chart of `market` opens with.
pub fn layout_for(saved: &Saved, market: &str) -> ChartLayout {
    ChartLayout {
        style: saved.style,
        studies: saved.studies.clone(),
        drawings: saved.drawings.get(market).cloned().unwrap_or_default(),
    }
}

/// Keep `layout` as the chart of `market` has it now.
pub fn store(market: &str, layout: &ChartLayout) {
    let mut saved = load();
    saved.style = layout.style;
    saved.studies.clone_from(&layout.studies);
    if layout.drawings.is_empty() {
        saved.drawings.remove(market);
    } else {
        saved.drawings.insert(market.to_string(), layout.drawings.clone());
    }
    let Ok(json) = serde_json::to_vec_pretty(&saved) else { return };
    let _ = write_private(&path(), &json);
}
