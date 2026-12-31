use std::{
    io::{self, Write},
    time::Duration,
};

use crate::core::analytics::{AnalyticsOperation, AnalyticsReport, OperationSummary};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessMetrics {
    pub startup_duration: Duration,
    pub peak_rss_bytes: Option<u64>,
}

impl ProcessMetrics {
    pub fn capture(startup_duration: Duration) -> Self {
        Self {
            startup_duration,
            peak_rss_bytes: peak_rss_bytes(),
        }
    }
}

pub fn write_report(
    report: &AnalyticsReport,
    process: ProcessMetrics,
    writer: &mut impl Write,
) -> io::Result<()> {
    for metric in &report.operations {
        let status = status(metric.is_error);
        match &metric.operation {
            AnalyticsOperation::Model { iteration } => writeln!(
                writer,
                "[analytics] model iteration={iteration} duration_ms={:.3} status={status}",
                millis(metric.duration)
            )?,
            AnalyticsOperation::Tool { call_id, name } => writeln!(
                writer,
                "[analytics] tool name={name} call_id={call_id} duration_ms={:.3} status={status}",
                millis(metric.duration)
            )?,
        }
    }

    let model = report.model_summary();
    let tools = report.tool_summaries();
    let tool_summary =
        tools
            .values()
            .copied()
            .fold(OperationSummary::default(), |mut total, summary| {
                total.calls += summary.calls;
                total.errors += summary.errors;
                total.total_duration += summary.total_duration;
                total.max_duration = total.max_duration.max(summary.max_duration);
                total
            });
    writeln!(
        writer,
        "[analytics] summary duration_ms={:.3} status={} model_calls={} model_errors={} model_total_ms={:.3} tool_calls={} tool_errors={} tools_total_ms={:.3}",
        millis(report.total_duration),
        status(report.is_error),
        model.calls,
        model.errors,
        millis(model.total_duration),
        tool_summary.calls,
        tool_summary.errors,
        millis(tool_summary.total_duration),
    )?;
    writeln!(
        writer,
        "[analytics] usage responses={} prompt_tokens={} completion_tokens={} total_tokens={}",
        report.usage.responses,
        report.usage.prompt_tokens,
        report.usage.completion_tokens,
        report.usage.total_tokens,
    )?;
    let peak_rss = process
        .peak_rss_bytes
        .map_or_else(|| "unknown".to_string(), |bytes| bytes.to_string());
    writeln!(
        writer,
        "[analytics] process startup_ms={:.3} peak_rss_bytes={peak_rss}",
        millis(process.startup_duration),
    )?;

    for (name, summary) in tools {
        writeln!(
            writer,
            "[analytics] tool_summary name={name} calls={} errors={} total_ms={:.3} average_ms={:.3} max_ms={:.3}",
            summary.calls,
            summary.errors,
            millis(summary.total_duration),
            millis(summary.average_duration()),
            millis(summary.max_duration),
        )?;
    }
    Ok(())
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn status(is_error: bool) -> &'static str {
    if is_error { "error" } else { "ok" }
}

#[cfg(unix)]
fn peak_rss_bytes() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    max_rss_bytes(unsafe { usage.assume_init() }.ru_maxrss)
}

#[cfg(not(unix))]
fn peak_rss_bytes() -> Option<u64> {
    None
}

#[cfg(target_os = "macos")]
fn max_rss_bytes(value: i64) -> Option<u64> {
    u64::try_from(value).ok()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn max_rss_bytes(value: i64) -> Option<u64> {
    u64::try_from(value)
        .ok()
        .map(|value| value.saturating_mul(1024))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::core::analytics::{OperationMetric, UsageSummary};

    #[test]
    fn formats_operations_usage_process_metrics_and_aggregated_summary() {
        let report = AnalyticsReport {
            total_duration: Duration::from_micros(30_250),
            is_error: false,
            operations: vec![
                OperationMetric {
                    operation: AnalyticsOperation::Model { iteration: 1 },
                    duration: Duration::from_micros(20_125),
                    is_error: false,
                },
                OperationMetric {
                    operation: AnalyticsOperation::Tool {
                        call_id: "call-1".to_string(),
                        name: "grep".to_string(),
                    },
                    duration: Duration::from_micros(10_125),
                    is_error: true,
                },
            ],
            usage: UsageSummary {
                responses: 2,
                prompt_tokens: 11,
                completion_tokens: 22,
                total_tokens: 33,
            },
        };
        let process = ProcessMetrics {
            startup_duration: Duration::from_micros(1_250),
            peak_rss_bytes: Some(4096),
        };
        let mut output = Vec::new();

        write_report(&report, process, &mut output).unwrap();

        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("[analytics] model iteration=1 duration_ms=20.125 status=ok"));
        assert!(
            output.contains(
                "[analytics] tool name=grep call_id=call-1 duration_ms=10.125 status=error"
            )
        );
        assert!(output.contains(
            "[analytics] summary duration_ms=30.250 status=ok model_calls=1 model_errors=0 model_total_ms=20.125 tool_calls=1 tool_errors=1 tools_total_ms=10.125"
        ));
        assert!(output.contains(
            "[analytics] usage responses=2 prompt_tokens=11 completion_tokens=22 total_tokens=33"
        ));
        assert!(output.contains("[analytics] process startup_ms=1.250 peak_rss_bytes=4096"));
        assert!(output.contains(
            "[analytics] tool_summary name=grep calls=1 errors=1 total_ms=10.125 average_ms=10.125 max_ms=10.125"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn converts_platform_max_rss_to_bytes() {
        #[cfg(target_os = "macos")]
        assert_eq!(max_rss_bytes(42), Some(42));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(max_rss_bytes(42), Some(42 * 1024));
        assert_eq!(max_rss_bytes(-1), None);
    }
}
