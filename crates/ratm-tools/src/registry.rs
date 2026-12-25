//! Central tool registry exposing `READ_ONLY` corpus tools and control tool specs.

use std::collections::BTreeMap;
use std::sync::Arc;

use ratm_domain::llm::ToolSpec;

use crate::base::ReadOnlyCorpusTool;
use crate::corpus_tools::{
    ListDirectoryTool, ReadFileLinesTool, ReadPdfPagesTool, SearchCorpusTool,
};
use crate::plan_tool::build_update_plan_tool_spec;
use crate::submit_tool::build_submit_report_tool_spec;

pub struct ToolRegistry {
    read_tools: BTreeMap<String, Arc<dyn ReadOnlyCorpusTool>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::with_tools(None)
    }
}

impl ToolRegistry {
    #[must_use]
    pub fn with_tools(tools: Option<Vec<Arc<dyn ReadOnlyCorpusTool>>>) -> Self {
        let list: Vec<Arc<dyn ReadOnlyCorpusTool>> = tools.unwrap_or_else(|| {
            vec![
                Arc::new(ListDirectoryTool),
                Arc::new(SearchCorpusTool),
                Arc::new(ReadFileLinesTool),
                Arc::new(ReadPdfPagesTool),
            ]
        });
        let mut map = BTreeMap::new();
        for tool in list {
            map.insert(tool.name().to_string(), tool);
        }
        Self { read_tools: map }
    }

    #[must_use]
    pub fn get_read_tool(&self, name: &str) -> Option<Arc<dyn ReadOnlyCorpusTool>> {
        self.read_tools.get(name).cloned()
    }

    #[must_use]
    pub fn all_llm_specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self.read_tools.values().map(|t| t.to_spec()).collect();
        specs.push(build_update_plan_tool_spec());
        specs.push(build_submit_report_tool_spec());
        specs
    }
}
