//! Drive a real pi process end to end and print what arrives.
//!
//!   cargo run -p pi_rpc --example smoke -- <pi binary> <cwd> "<prompt>" [extension.ts]
//!
//! Approval requests from the Peregrine extension are answered with `allow`.

use std::path::PathBuf;
use std::time::Duration;

use futures_lite::future::block_on;
use pi_rpc::*;

fn main() -> Result<(), PiError> {
    let mut args = std::env::args().skip(1);
    let binary = PathBuf::from(args.next().expect("pi binary"));
    let cwd = PathBuf::from(args.next().expect("cwd"));
    let prompt = args.next().expect("prompt");
    let extension: Vec<String> = args.next().map(|path| vec!["--extension".into(), path]).unwrap_or_default();

    let config = PiConfig { binary, cwd, args: extension, env: Vec::new() };
    let (client, incoming) = PiClient::spawn(&config)?;

    block_on(async {
        let models: AvailableModels = client.request_as(Command::GetAvailableModels).await?;
        println!("models: {:?}", models.models.iter().map(|m| format!("{}/{}", m.provider, m.id)).collect::<Vec<_>>());
        if let Some(model) = models.models.first() {
            client
                .request(Command::SetModel { provider: model.provider.clone(), model_id: model.id.clone() })
                .await?;
        }
        let started = client
            .request(Command::Prompt { message: prompt, images: Vec::new(), streaming_behavior: None })
            .await?;
        println!("prompt -> {started}");

        while let Ok(message) = incoming.recv().await {
            match message {
                Incoming::Event(Event::MessageUpdate { event: AssistantMessageEvent::TextDelta { delta, .. }, .. }) => {
                    print!("{delta}")
                }
                Incoming::Event(Event::MessageUpdate { .. }) => {}
                Incoming::Event(Event::AgentSettled { aborted }) => {
                    println!("\n[settled aborted={aborted}]");
                    break;
                }
                Incoming::Event(event) => println!("\n[event] {event:?}"),
                Incoming::UiRequest(request) if request.expects_response() => {
                    println!("\n[ui] {} {:?} {:?}", request.method, request.title, request.options);
                    client.respond_ui(&ExtensionUiResponse {
                        id: request.id,
                        answer: UiAnswer::Value { value: "allow".into() },
                    })?;
                }
                Incoming::UiRequest(request) => println!("\n[ui notify] {request:?}"),
                Incoming::Unknown(value) => println!("\n[unknown] {value}"),
                Incoming::Log(line) => println!("[stderr] {line}"),
                Incoming::Exited(code) => {
                    println!("[exited {code:?}]");
                    break;
                }
            }
        }
        let stats: SessionStats = client.request_as(Command::GetSessionStats).await?;
        println!("stats: {stats:?}");
        Ok::<_, PiError>(())
    })?;

    client.shutdown(Duration::from_secs(2));
    println!("pi running after shutdown: {}", client.is_running());
    Ok(())
}
