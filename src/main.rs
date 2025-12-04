use clap::Parser;
use color_eyre::Result;
use crossterm::event::{self, Event, KeyCode};
use ratatui::{DefaultTerminal, Frame};
use std::collections::VecDeque;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "amionline")]
#[command(about = "A TUI application to continuously ping a host and display connectivity status")]
#[command(version)]
struct Args {
    /// Target IP address or hostname to ping
    #[arg(short, long, default_value = "google.com")]
    target: String,

    /// Ping interval in seconds
    #[arg(short, long, default_value = "1")]
    interval: u64,

    /// Timeout for each ping in milliseconds
    #[arg(long, default_value = "5000")]
    timeout: u64,

    /// Exit after this many failed pings in a row (0 = never exit)
    #[arg(long, default_value = "0")]
    max_failures: u32,
}

#[derive(Clone)]
struct PingResult {
    timestamp: Instant,
    latency: Option<f64>, // None for failed pings
    success: bool,
}

#[derive(Clone)]
struct AppState {
    is_online: bool,
    last_ping_time: Option<std::time::Instant>,
    consecutive_failures: u32,
    total_pings: u64,
    successful_pings: u64,
    ping_history: VecDeque<PingResult>,
    max_history_size: usize,
}

/// Resolve hostname to IP address, supporting both hostnames and direct IP addresses
fn resolve_hostname(target: &str) -> std::io::Result<IpAddr> {
    // First try to parse as IP address directly
    if let Ok(ip) = target.parse::<IpAddr>() {
        return Ok(ip);
    }

    // If that fails, try DNS resolution
    let socket_addrs: Vec<_> = format!("{}:0", target).to_socket_addrs()?.collect();

    if let Some(socket_addr) = socket_addrs.first() {
        Ok(socket_addr.ip())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "No IP addresses found for hostname",
        ))
    }
}

fn run(mut terminal: DefaultTerminal, args: Args) -> Result<()> {
    // Resolve hostname to IP address
    let target_ip = resolve_hostname(&args.target)
        .map_err(|e| color_eyre::eyre::eyre!("Failed to resolve '{}': {}", args.target, e))?;

    let state = Arc::new(Mutex::new(AppState {
        is_online: false,
        last_ping_time: None,
        consecutive_failures: 0,
        total_pings: 0,
        successful_pings: 0,
        ping_history: VecDeque::new(),
        max_history_size: 100, // Keep last 100 pings
    }));

    // Start ping thread
    let ping_state = Arc::clone(&state);
    let interval = Duration::from_secs(args.interval);
    let max_failures = args.max_failures;

    thread::spawn(move || {
        loop {
            let start_time = Instant::now();
            let ping_result = ping::new(target_ip).send();
            let mut state = ping_state.lock().unwrap();

            state.total_pings += 1;
            state.last_ping_time = Some(std::time::Instant::now());

            let (success, latency) = match ping_result {
                Ok(response) => {
                    let latency_ms = response.rtt.as_secs_f64() * 1000.0;
                    state.is_online = true;
                    state.successful_pings += 1;
                    state.consecutive_failures = 0;
                    (true, Some(latency_ms))
                }
                Err(_) => {
                    state.is_online = false;
                    state.consecutive_failures += 1;
                    (false, None)
                }
            };

            // Add to history
            let ping_record = PingResult {
                timestamp: start_time,
                latency,
                success,
            };

            state.ping_history.push_back(ping_record);
            if state.ping_history.len() > state.max_history_size {
                state.ping_history.pop_front();
            }

            let should_exit = max_failures > 0 && state.consecutive_failures >= max_failures;
            drop(state);

            if should_exit {
                std::process::exit(1);
            }

            thread::sleep(interval);
        }
    });

    loop {
        let current_state = {
            let state = state.lock().unwrap();
            state.clone()
        };

        terminal.draw(|frame| render(frame, &current_state, &args.target))?;

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                if key.code == KeyCode::Char('q') || key.code == KeyCode::Esc {
                    break Ok(());
                }
            }
        }
    }
}

fn render(frame: &mut Frame, state: &AppState, target: &str) {
    use ratatui::{
        layout::{Constraint, Direction, Layout},
        style::{Color, Style},
        symbols,
        text::{Line, Span},
        widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph},
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Status
            Constraint::Length(5), // Stats
            Constraint::Min(8),    // Latency chart
            Constraint::Length(6), // Success/failure timeline
            Constraint::Length(3), // Help
        ])
        .split(frame.area());

    // Status display
    let status_text = if state.is_online { "Online" } else { "Offline" };
    let status_color = if state.is_online {
        Color::Green
    } else {
        Color::Red
    };

    let status = Paragraph::new(status_text)
        .style(Style::default().fg(status_color))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Connection Status"),
        );
    frame.render_widget(status, chunks[0]);

    // Target and stats
    let success_rate = if state.total_pings > 0 {
        (state.successful_pings as f64 / state.total_pings as f64) * 100.0
    } else {
        0.0
    };

    let avg_latency = if !state.ping_history.is_empty() {
        let successful_pings: Vec<f64> = state
            .ping_history
            .iter()
            .filter_map(|p| p.latency)
            .collect();
        if !successful_pings.is_empty() {
            successful_pings.iter().sum::<f64>() / successful_pings.len() as f64
        } else {
            0.0
        }
    } else {
        0.0
    };

    let info_text = vec![
        Line::from(vec![
            Span::raw("Target: "),
            Span::styled(target, Style::default().fg(Color::Cyan)),
        ]),
        Line::from(format!(
            "Success Rate: {:.1}% ({}/{})",
            success_rate, state.successful_pings, state.total_pings
        )),
        Line::from(format!(
            "Avg Latency: {:.2}ms | Failures: {}",
            avg_latency, state.consecutive_failures
        )),
    ];

    let info =
        Paragraph::new(info_text).block(Block::default().borders(Borders::ALL).title("Statistics"));
    frame.render_widget(info, chunks[1]);

    // Latency chart
    if !state.ping_history.is_empty() {
        let latency_data: Vec<(f64, f64)> = state
            .ping_history
            .iter()
            .enumerate()
            .filter_map(|(i, ping)| ping.latency.map(|lat| (i as f64, lat)))
            .collect();

        if !latency_data.is_empty() {
            let max_latency = latency_data
                .iter()
                .map(|(_, lat)| *lat)
                .fold(0.0, f64::max)
                .max(50.0); // At least 50ms range

            let datasets = vec![Dataset::default()
                .name("Latency (ms)")
                .marker(symbols::Marker::Braille)
                .style(Style::default().fg(Color::Green))
                .graph_type(GraphType::Line)
                .data(&latency_data)];

            let chart = Chart::new(datasets)
                .block(
                    Block::default()
                        .title("Ping Latency History")
                        .borders(Borders::ALL),
                )
                .x_axis(
                    Axis::default()
                        .title("Ping Number")
                        .style(Style::default().fg(Color::Gray))
                        .bounds([0.0, state.ping_history.len() as f64]),
                )
                .y_axis(
                    Axis::default()
                        .title("Latency (ms)")
                        .style(Style::default().fg(Color::Gray))
                        .bounds([0.0, max_latency]),
                );
            frame.render_widget(chart, chunks[2]);
        } else {
            let no_data = Paragraph::new("No successful pings to display")
                .block(
                    Block::default()
                        .title("Ping Latency History")
                        .borders(Borders::ALL),
                )
                .style(Style::default().fg(Color::Yellow));
            frame.render_widget(no_data, chunks[2]);
        }
    }

    // Success/failure timeline
    if !state.ping_history.is_empty() {
        let timeline_data: Vec<(f64, f64)> = state
            .ping_history
            .iter()
            .enumerate()
            .map(|(i, ping)| (i as f64, if ping.success { 1.0 } else { 0.0 }))
            .collect();

        let datasets = vec![Dataset::default()
            .name("Success/Failure")
            .marker(symbols::Marker::Block)
            .style(Style::default().fg(Color::Blue))
            .graph_type(GraphType::Line)
            .data(&timeline_data)];

        let timeline_chart = Chart::new(datasets)
            .block(
                Block::default()
                    .title("Success Timeline (1=Success, 0=Failure)")
                    .borders(Borders::ALL),
            )
            .x_axis(
                Axis::default()
                    .title("Ping Number")
                    .style(Style::default().fg(Color::Gray))
                    .bounds([0.0, state.ping_history.len() as f64]),
            )
            .y_axis(
                Axis::default()
                    .style(Style::default().fg(Color::Gray))
                    .bounds([-0.1, 1.1]),
            );
        frame.render_widget(timeline_chart, chunks[3]);
    }

    // Instructions
    let help = Paragraph::new("Press 'q' or 'Esc' to quit")
        .block(Block::default().borders(Borders::ALL).title("Controls"));
    frame.render_widget(help, chunks[4]);
}

fn main() -> Result<()> {
    let args = Args::parse();

    color_eyre::install()?;
    let terminal = ratatui::init();
    let result = run(terminal, args);
    ratatui::restore();
    result
}
