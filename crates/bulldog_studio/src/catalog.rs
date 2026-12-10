//! Complete runtime registry of all 152 **Bulldog Complements** OpenFX plugins
//! across the 9 suites, plus curated multi-effect studio workspace templates.

use std::collections::HashMap;

use bulldog_core::{
    EffectDescriptor, EffectPlugin, ParamSet, ParamValue, StudioStack, StudioStackNode,
};

/// Metadata and live instance for a registered plugin inside `bulldog_studio`.
pub struct CatalogEntry {
    pub suite_id: &'static str,
    pub suite_name: &'static str,
    pub descriptor: EffectDescriptor,
    pub plugin: Box<dyn EffectPlugin>,
}

impl core::fmt::Debug for CatalogEntry {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CatalogEntry")
            .field("suite_id", &self.suite_id)
            .field("suite_name", &self.suite_name)
            .field("identifier", &self.descriptor.identifier)
            .finish_non_exhaustive()
    }
}

/// Curated one-click starter workspaces showcasing Level 2 studio workflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceTemplate {
    LooksChain,
    RotoMatte,
    CornerPin,
    TravelRoute,
    BroadcastTitle,
    Transition3d,
    MediaGenerators,
}

impl WorkspaceTemplate {
    /// All available studio workspace presets.
    pub const ALL: &'static [Self] = &[
        Self::LooksChain,
        Self::RotoMatte,
        Self::CornerPin,
        Self::TravelRoute,
        Self::BroadcastTitle,
        Self::Transition3d,
        Self::MediaGenerators,
    ];

    /// Display label shown in the top toolbar.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LooksChain => "Looks & Film Chain",
            Self::RotoMatte => "Rotoscope Matte",
            Self::CornerPin => "Corner Pin Insert",
            Self::TravelRoute => "Travel Route Map",
            Self::BroadcastTitle => "Title & Callout",
            Self::Transition3d => "3D Transition",
            Self::MediaGenerators => "Media Generators",
        }
    }
}

/// All 9 suites' short IDs and display titles in canonical order.
pub const SUITE_FILTERS: &[(&str, &str)] = &[
    ("continuus", "Continuus"),
    ("sapphirus", "Sapphirus"),
    ("dulcia_nitentia", "Dulcia Nitentia"),
    ("caeruleus_nebulosus", "Caeruleus Nebulosus"),
    ("transitions_3d", "3D Transitions"),
    ("tracker_man", "TrackerMan"),
    ("glass_brokers", "Glass Brokers"),
    ("universum", "Universum"),
    ("particulae_legales", "Particulae Legales"),
];

/// In-memory catalog of every plugin compiled into the Bulldog Complements workspace.
#[derive(Debug)]
pub struct StudioCatalog {
    entries: Vec<CatalogEntry>,
    index_by_id: HashMap<String, usize>,
}

impl StudioCatalog {
    /// Loads all plugins across all 9 suites in deterministic order.
    #[must_use]
    pub fn load_all() -> Self {
        let suites = [
            ("continuus", "Continuus", continuus::suite_plugins()),
            ("sapphirus", "Sapphirus", sapphirus::suite_plugins()),
            (
                "dulcia_nitentia",
                "Dulcia Nitentia",
                dulcia_nitentia::suite_plugins(),
            ),
            (
                "caeruleus_nebulosus",
                "Caeruleus Nebulosus",
                caeruleus_nebulosus::suite_plugins(),
            ),
            (
                "transitions_3d",
                "3D Transitions",
                transitions_3d::suite_plugins(),
            ),
            ("tracker_man", "TrackerMan", tracker_man::suite_plugins()),
            (
                "glass_brokers",
                "Glass Brokers",
                glass_brokers::suite_plugins(),
            ),
            ("universum", "Universum", universum::suite_plugins()),
            (
                "particulae_legales",
                "Particulae Legales",
                particulae_legales::suite_plugins(),
            ),
        ];

        let mut entries = Vec::with_capacity(160);
        let mut index_by_id = HashMap::with_capacity(160);
        for (suite_id, suite_name, plugins) in suites {
            for plugin in plugins {
                let descriptor = plugin.descriptor();
                let idx = entries.len();
                index_by_id.insert(descriptor.identifier.clone(), idx);
                entries.push(CatalogEntry {
                    suite_id,
                    suite_name,
                    descriptor,
                    plugin,
                });
            }
        }

        Self {
            entries,
            index_by_id,
        }
    }

    /// Total number of loaded OpenFX plugins.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no plugins are loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All catalog entries in deterministic suite order.
    #[must_use]
    pub fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    /// Looks up a catalog entry by OpenFX identifier.
    #[must_use]
    pub fn get(&self, plugin_id: &str) -> Option<&CatalogEntry> {
        let &idx = self.index_by_id.get(plugin_id)?;
        self.entries.get(idx)
    }

    /// Looks up a plugin trait object by OpenFX identifier.
    #[must_use]
    pub fn plugin(&self, plugin_id: &str) -> Option<&dyn EffectPlugin> {
        self.get(plugin_id).map(|e| e.plugin.as_ref())
    }

    /// Builds a default [`StudioStackNode`] for `plugin_id`.
    #[must_use]
    pub fn default_node(&self, plugin_id: &str) -> Option<StudioStackNode> {
        let entry = self.get(plugin_id)?;
        let params = ParamSet::defaults_from(&entry.descriptor.params);
        Some(StudioStackNode::new(
            entry.descriptor.identifier.clone(),
            entry.descriptor.label.clone(),
            params,
        ))
    }

    /// Filters catalog indices by optional suite ID and case-insensitive substring query.
    #[must_use]
    pub fn filtered_indices(&self, suite_filter: Option<&str>, query: &str) -> Vec<usize> {
        let needle = query.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                if let Some(suite) = suite_filter {
                    if entry.suite_id != suite {
                        return false;
                    }
                }
                if needle.is_empty() {
                    return true;
                }
                entry
                    .descriptor
                    .label
                    .to_ascii_lowercase()
                    .contains(&needle)
                    || entry
                        .descriptor
                        .identifier
                        .to_ascii_lowercase()
                        .contains(&needle)
                    || entry
                        .descriptor
                        .description
                        .to_ascii_lowercase()
                        .contains(&needle)
                    || entry.suite_name.to_ascii_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Builds a ready-to-edit [`StudioStack`] for a curated workspace template.
    #[must_use]
    pub fn build_template(&self, template: WorkspaceTemplate) -> StudioStack {
        let mut stack = StudioStack::new(template.label());
        match template {
            WorkspaceTemplate::LooksChain => {
                if let Some(mut n) = self.default_node(dulcia_nitentia::FILMIC_CURVE_ID) {
                    n.params
                        .insert("contrast".to_owned(), ParamValue::Double(1.18));
                    let _ = stack.push_node(n);
                }
                if let Some(mut n) = self.default_node(dulcia_nitentia::AERIAL_DEHAZE_ID) {
                    n.params
                        .insert("strength".to_owned(), ParamValue::Double(0.35));
                    let _ = stack.push_node(n);
                }
                if let Some(mut n) = self.default_node(sapphirus::OPTICAL_GLOW_ID) {
                    n.params
                        .insert("intensity".to_owned(), ParamValue::Double(0.65));
                    let _ = stack.push_node(n);
                }
                if let Some(mut n) = self.default_node(dulcia_nitentia::FILM_GRAIN_ID) {
                    n.params
                        .insert("amount".to_owned(), ParamValue::Double(0.22));
                    let _ = stack.push_node(n);
                }
            }
            WorkspaceTemplate::RotoMatte => {
                if let Some(mut n) = self.default_node(tracker_man::POLY_MATTE_ID) {
                    n.params
                        .insert("output_mode".to_owned(), ParamValue::Choice(2));
                    let _ = stack.push_node(n);
                }
            }
            WorkspaceTemplate::CornerPin => {
                if let Some(n) = self.default_node(tracker_man::CORNER_INSERT_ID) {
                    let _ = stack.push_node(n);
                }
            }
            WorkspaceTemplate::TravelRoute => {
                if let Some(mut n) = self.default_node(caeruleus_nebulosus::ROUTE_TRACE_ID) {
                    n.params
                        .insert("progress".to_owned(), ParamValue::Double(0.85));
                    let _ = stack.push_node(n);
                }
            }
            WorkspaceTemplate::BroadcastTitle => {
                if let Some(n) = self.default_node(caeruleus_nebulosus::LOWER_THIRD_ID) {
                    let _ = stack.push_node(n);
                }
                if let Some(n) = self.default_node(caeruleus_nebulosus::CALLOUT_TAG_ID) {
                    let _ = stack.push_node(n);
                }
            }
            WorkspaceTemplate::Transition3d => {
                if let Some(mut n) = self.default_node(transitions_3d::CUBE_SPIN_ID) {
                    n.params
                        .insert("Transition".to_owned(), ParamValue::Double(0.42));
                    let _ = stack.push_node(n);
                }
            }
            WorkspaceTemplate::MediaGenerators => {
                if let Some(n) = self.default_node(universum::MOTION_GRID_ID) {
                    let _ = stack.push_node(n);
                }
                if let Some(n) = self.default_node(caeruleus_nebulosus::TEXT_TITLE_ID) {
                    let _ = stack.push_node(n);
                }
            }
        }
        stack
    }
}
