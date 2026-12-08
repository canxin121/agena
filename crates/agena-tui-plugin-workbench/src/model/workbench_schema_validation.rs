//! Schema inspection, materialization, and validation helpers.

mod config_rows;
mod formats;
mod schema_introspection;
mod schema_materialization;
mod schema_validation;

pub(crate) use self::{
    config_rows::*, formats::*, schema_introspection::*, schema_materialization::*,
    schema_validation::*,
};

/// Public helper exports for config focus cycling, enum merging, and schema introspection.
pub mod api {
    pub use super::config_rows::{next_config_focus, previous_config_focus};
    pub use super::formats::merge_multi_enum_selection;
    pub use super::schema_introspection::schema_enum_values;
}
