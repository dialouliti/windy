use std::{collections::BTreeMap, time::Duration};

use crate::core::gateway::Usage;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageSummary {
    pub responses: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnalyticsOperation {
    Model { iteration: usize },
    Tool { call_id: String, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationMetric {
    pub operation: AnalyticsOperation,
    pub duration: Duration,
    pub is_error: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalyticsReport {
    pub total_duration: Duration,
    pub is_error: bool,
    pub operations: Vec<OperationMetric>,
    pub usage: UsageSummary,
}

impl AnalyticsReport {
    pub fn model_summary(&self) -> OperationSummary {
        let mut summary = OperationSummary::default();
        for metric in &self.operations {
            if matches!(metric.operation, AnalyticsOperation::Model { .. }) {
                summary.record(metric);
            }
        }
        summary
    }

    pub fn tool_summaries(&self) -> BTreeMap<&str, OperationSummary> {
        let mut summaries = BTreeMap::new();
        for metric in &self.operations {
            if let AnalyticsOperation::Tool { name, .. } = &metric.operation {
                summaries
                    .entry(name.as_str())
                    .or_insert_with(OperationSummary::default)
                    .record(metric);
            }
        }
        summaries
    }

    pub(crate) fn record_model(&mut self, iteration: usize, duration: Duration, is_error: bool) {
        self.operations.push(OperationMetric {
            operation: AnalyticsOperation::Model { iteration },
            duration,
            is_error,
        });
    }

    pub(crate) fn record_tool(
        &mut self,
        call_id: String,
        name: String,
        duration: Duration,
        is_error: bool,
    ) {
        self.operations.push(OperationMetric {
            operation: AnalyticsOperation::Tool { call_id, name },
            duration,
            is_error,
        });
    }

    pub(crate) fn record_usage(&mut self, usage: Option<Usage>) {
        let Some(usage) = usage else {
            return;
        };
        self.usage.responses += 1;
        self.usage.prompt_tokens = self
            .usage
            .prompt_tokens
            .saturating_add(u64::from(usage.prompt_tokens));
        self.usage.completion_tokens = self
            .usage
            .completion_tokens
            .saturating_add(u64::from(usage.completion_tokens));
        self.usage.total_tokens = self
            .usage
            .total_tokens
            .saturating_add(u64::from(usage.total_tokens));
    }

    pub(crate) fn finish(&mut self, total_duration: Duration, is_error: bool) {
        self.total_duration = total_duration;
        self.is_error = is_error;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OperationSummary {
    pub calls: usize,
    pub errors: usize,
    pub total_duration: Duration,
    pub max_duration: Duration,
}

impl OperationSummary {
    pub fn average_duration(&self) -> Duration {
        if self.calls == 0 {
            Duration::ZERO
        } else {
            self.total_duration.div_f64(self.calls as f64)
        }
    }

    fn record(&mut self, metric: &OperationMetric) {
        self.calls += 1;
        self.errors += usize::from(metric.is_error);
        self.total_duration += metric.duration;
        self.max_duration = self.max_duration.max(metric.duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metric(operation: AnalyticsOperation, millis: u64, is_error: bool) -> OperationMetric {
        OperationMetric {
            operation,
            duration: Duration::from_millis(millis),
            is_error,
        }
    }

    #[test]
    fn aggregates_model_and_tool_operations() {
        let report = AnalyticsReport {
            total_duration: Duration::from_millis(50),
            is_error: false,
            operations: vec![
                metric(AnalyticsOperation::Model { iteration: 1 }, 10, false),
                metric(
                    AnalyticsOperation::Tool {
                        call_id: "call-1".to_string(),
                        name: "grep".to_string(),
                    },
                    5,
                    false,
                ),
                metric(
                    AnalyticsOperation::Tool {
                        call_id: "call-2".to_string(),
                        name: "grep".to_string(),
                    },
                    15,
                    true,
                ),
                metric(
                    AnalyticsOperation::Tool {
                        call_id: "call-3".to_string(),
                        name: "database".to_string(),
                    },
                    20,
                    false,
                ),
            ],
            usage: UsageSummary::default(),
        };

        let model = report.model_summary();
        assert_eq!(model.calls, 1);
        assert_eq!(model.errors, 0);
        assert_eq!(model.total_duration, Duration::from_millis(10));

        let tools = report.tool_summaries();
        let grep = tools["grep"];
        assert_eq!(grep.calls, 2);
        assert_eq!(grep.errors, 1);
        assert_eq!(grep.total_duration, Duration::from_millis(20));
        assert_eq!(grep.average_duration(), Duration::from_millis(10));
        assert_eq!(grep.max_duration, Duration::from_millis(15));
        assert_eq!(tools["database"].calls, 1);
    }

    #[test]
    fn aggregates_usage_and_ignores_missing_values() {
        let mut report = AnalyticsReport::default();

        report.record_usage(Some(Usage {
            prompt_tokens: 1,
            completion_tokens: 2,
            total_tokens: 3,
        }));
        report.record_usage(None);
        report.record_usage(Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 20,
            total_tokens: 30,
        }));

        assert_eq!(
            report.usage,
            UsageSummary {
                responses: 2,
                prompt_tokens: 11,
                completion_tokens: 22,
                total_tokens: 33,
            }
        );
    }

    #[test]
    fn empty_summary_has_zero_average() {
        assert_eq!(
            OperationSummary::default().average_duration(),
            Duration::ZERO
        );
    }
}
