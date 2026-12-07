//! Network history charts for the Monitoring page: download / upload across all
//! physical adapters, and latency to the internet target. Same look as the
//! CPU / GPU charts in `charts.rs` (transparent canvas, theme-coloured guides).

use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

use crate::i18n;

/// Samples kept: the daemon sends telemetry every 3 s, so 60 ≈ 3 minutes.
pub(super) const NET_HISTORY_LEN: usize = 60;

const RX_COLOR: (f64, f64, f64) = (0.20, 0.72, 0.47);
const TX_COLOR: (f64, f64, f64) = (0.25, 0.55, 0.95);
const PING_COLOR: (f64, f64, f64) = (0.93, 0.62, 0.20);
const LOSS_COLOR: (f64, f64, f64) = (0.88, 0.27, 0.32);

/// A chart line: values (`None` = gap), colour, and whether to fill under it.
type Series<'a> = (&'a Vec<Option<f64>>, (f64, f64, f64), bool);

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct NetSample {
    pub(super) rx_bps: f64,
    pub(super) tx_bps: f64,
    /// Internet latency; `None` for a lost ping or no measurement yet.
    pub(super) ping_ms: Option<f64>,
    /// The last ping to the internet target got no reply.
    pub(super) ping_lost: bool,
}

pub(super) type NetHistory = Rc<RefCell<Vec<NetSample>>>;

pub(super) fn new_history() -> NetHistory {
    Rc::new(RefCell::new(vec![NetSample::default(); NET_HISTORY_LEN]))
}

/// One history sample from the daemon's network telemetry.
pub(super) fn sample_from(net: &omen_types::NetworkTelemetry) -> NetSample {
    let (rx, tx) = net
        .adapters
        .iter()
        .filter(|a| a.connected)
        .fold((0.0, 0.0), |(r, t), a| (r + a.rx_bps, t + a.tx_bps));
    let (ping_ms, ping_lost) = match &net.internet {
        Some(p) => (p.last_ms, p.samples > 0 && p.last_ms.is_none()),
        None => (None, false),
    };
    NetSample {
        rx_bps: rx,
        tx_bps: tx,
        ping_ms,
        ping_lost,
    }
}

pub(super) fn push(history: &NetHistory, sample: NetSample, areas: &[&gtk::DrawingArea]) {
    {
        let mut h = history.borrow_mut();
        h.remove(0);
        h.push(sample);
    }
    for a in areas {
        a.queue_draw();
    }
}

/// Round up to a "nice" chart ceiling: 1, 2 or 5 × 10ⁿ.
pub(super) fn nice_ceiling(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        return 1.0;
    }
    let exp = v.log10().floor();
    let base = 10f64.powf(exp);
    for m in [1.0, 2.0, 5.0, 10.0] {
        if v <= m * base + f64::EPSILON * base {
            return m * base;
        }
    }
    10.0 * base
}

fn chart_area(height: i32) -> gtk::DrawingArea {
    gtk::DrawingArea::builder()
        .content_height(height)
        .hexpand(true)
        .build()
}

/// Throughput chart (download + upload).
pub(super) fn build_throughput_chart(history: NetHistory) -> gtk::DrawingArea {
    let da = chart_area(96);
    da.set_draw_func(move |widget, cr, w, h| {
        let hist = history.borrow();
        let peak = hist
            .iter()
            .map(|s| s.rx_bps.max(s.tx_bps))
            .fold(0.0, f64::max);
        // Floor at 64 KB/s so an idle link does not magnify noise.
        let max = nice_ceiling(peak.max(64.0 * 1024.0));
        let rx: Vec<Option<f64>> = hist.iter().map(|s| Some(s.rx_bps)).collect();
        let tx: Vec<Option<f64>> = hist.iter().map(|s| Some(s.tx_bps)).collect();
        let last = hist.last().copied().unwrap_or_default();
        draw_chart(
            widget,
            cr,
            w,
            h,
            max,
            &omen_types::format_rate(max),
            &[(&rx, RX_COLOR, true), (&tx, TX_COLOR, false)],
            &[],
            &format!(
                "↓ {}  ↑ {}",
                omen_types::format_rate(last.rx_bps),
                omen_types::format_rate(last.tx_bps)
            ),
        );
    });
    da
}

/// Latency chart (internet target), with lost pings marked.
pub(super) fn build_latency_chart(history: NetHistory) -> gtk::DrawingArea {
    let da = chart_area(96);
    da.set_draw_func(move |widget, cr, w, h| {
        let hist = history.borrow();
        let peak = hist.iter().filter_map(|s| s.ping_ms).fold(0.0, f64::max);
        // Floor at 20 ms: a 2 ms line should look low, not full-height.
        let max = nice_ceiling(peak.max(20.0));
        let ping: Vec<Option<f64>> = hist.iter().map(|s| s.ping_ms).collect();
        let lost: Vec<usize> = hist
            .iter()
            .enumerate()
            .filter(|(_, s)| s.ping_lost)
            .map(|(i, _)| i)
            .collect();
        let caption = match hist.last().and_then(|s| s.ping_ms) {
            Some(ms) => format!("{} {:.1} ms", i18n::t("net_internet"), ms),
            None => i18n::t("net_internet").to_string(),
        };
        draw_chart(
            widget,
            cr,
            w,
            h,
            max,
            &format!("{:.0} ms", max),
            &[(&ping, PING_COLOR, true)],
            &lost,
            &caption,
        );
    });
    da
}

/// Shared line / area chart. Series values are drawn against `max`; `None`
/// leaves a gap. `loss_marks` are sample indexes marked at the bottom edge.
#[allow(clippy::too_many_arguments)]
fn draw_chart(
    widget: &gtk::DrawingArea,
    cr: &gtk::cairo::Context,
    w: i32,
    h: i32,
    max: f64,
    max_label: &str,
    series: &[Series<'_>],
    loss_marks: &[usize],
    caption: &str,
) {
    let n = series.first().map(|s| s.0.len()).unwrap_or(0);
    if n < 2 || w <= 4 || h <= 4 {
        return;
    }
    let fg = widget.color();
    let (fr, fgc, fb) = (fg.red() as f64, fg.green() as f64, fg.blue() as f64);
    let (wf, hf) = (w as f64, h as f64);
    let (pad_t, pad_b) = (18.0, 6.0);
    let chart_h = (hf - pad_t - pad_b).max(1.0);
    let step = wf / (n - 1) as f64;
    let y_of = |v: f64| pad_t + chart_h * (1.0 - (v / max).clamp(0.0, 1.0));

    cr.set_operator(gtk::cairo::Operator::Clear);
    let _ = cr.paint();
    cr.set_operator(gtk::cairo::Operator::Over);

    cr.set_line_width(1.0);
    cr.set_source_rgba(fr, fgc, fb, 0.07);
    for p in [0.0, 0.5, 1.0] {
        let y = (pad_t + chart_h * (1.0 - p)).round() + 0.5;
        cr.move_to(0.0, y);
        cr.line_to(wf, y);
        let _ = cr.stroke();
    }

    for (values, (r, g, b), fill) in series {
        // Contiguous runs of samples, so gaps stay gaps.
        let mut runs: Vec<Vec<(f64, f64)>> = Vec::new();
        let mut cur = Vec::new();
        for (i, v) in values.iter().enumerate() {
            match v {
                Some(v) => cur.push((i as f64 * step, y_of(*v))),
                None if !cur.is_empty() => runs.push(std::mem::take(&mut cur)),
                None => {}
            }
        }
        if !cur.is_empty() {
            runs.push(cur);
        }
        for run in &runs {
            if *fill && run.len() >= 2 {
                cr.move_to(run[0].0, pad_t + chart_h);
                for &(x, y) in run {
                    cr.line_to(x, y);
                }
                cr.line_to(run[run.len() - 1].0, pad_t + chart_h);
                cr.close_path();
                let grad = gtk::cairo::LinearGradient::new(0.0, pad_t, 0.0, pad_t + chart_h);
                grad.add_color_stop_rgba(0.0, *r, *g, *b, 0.22);
                grad.add_color_stop_rgba(1.0, *r, *g, *b, 0.01);
                let _ = cr.set_source(&grad);
                let _ = cr.fill();
            }
            cr.set_line_width(2.0);
            cr.set_line_join(gtk::cairo::LineJoin::Round);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.set_source_rgba(*r, *g, *b, 1.0);
            if run.len() == 1 {
                cr.arc(run[0].0, run[0].1, 1.8, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();
            } else {
                cr.move_to(run[0].0, run[0].1);
                for &(x, y) in &run[1..] {
                    cr.line_to(x, y);
                }
                let _ = cr.stroke();
            }
        }
    }

    let (lr, lg, lb) = LOSS_COLOR;
    cr.set_source_rgba(lr, lg, lb, 0.95);
    for &i in loss_marks {
        cr.arc(
            i as f64 * step,
            pad_t + chart_h - 2.5,
            2.5,
            0.0,
            std::f64::consts::TAU,
        );
        let _ = cr.fill();
    }

    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Normal,
    );
    cr.set_font_size(9.5);
    cr.set_source_rgba(fr, fgc, fb, 0.45);
    cr.move_to(2.0, 11.0);
    let _ = cr.show_text(max_label);

    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Bold,
    );
    cr.set_font_size(10.5);
    let cw = cr.text_extents(caption).map(|e| e.width()).unwrap_or(60.0);
    cr.set_source_rgba(fr, fgc, fb, 0.85);
    cr.move_to((wf - cw - 4.0).max(60.0), 11.0);
    let _ = cr.show_text(caption);
}

#[cfg(test)]
mod tests {
    use super::*;
    use omen_types::{NetAdapter, NetworkTelemetry, PingStats};

    #[test]
    fn nice_ceilings() {
        assert_eq!(nice_ceiling(0.0), 1.0);
        assert_eq!(nice_ceiling(3.0), 5.0);
        assert_eq!(nice_ceiling(20.0), 20.0);
        assert_eq!(nice_ceiling(21.0), 50.0);
        assert_eq!(nice_ceiling(70_000.0), 100_000.0);
        assert_eq!(nice_ceiling(f64::NAN), 1.0);
    }

    #[test]
    fn sample_sums_connected_adapters_and_marks_loss() {
        let net = NetworkTelemetry {
            adapters: vec![
                NetAdapter {
                    connected: true,
                    rx_bps: 100.0,
                    tx_bps: 10.0,
                    ..Default::default()
                },
                NetAdapter {
                    connected: true,
                    rx_bps: 50.0,
                    tx_bps: 5.0,
                    ..Default::default()
                },
                NetAdapter {
                    connected: false,
                    rx_bps: 999.0,
                    ..Default::default()
                },
            ],
            internet: Some(PingStats {
                last_ms: None,
                samples: 3,
                ..Default::default()
            }),
            gateway: None,
        };
        let s = sample_from(&net);
        assert_eq!((s.rx_bps, s.tx_bps), (150.0, 15.0));
        assert!(s.ping_lost && s.ping_ms.is_none());
        // Not measured yet (no watcher): no loss mark.
        let idle = sample_from(&NetworkTelemetry::default());
        assert!(!idle.ping_lost);
    }
}
