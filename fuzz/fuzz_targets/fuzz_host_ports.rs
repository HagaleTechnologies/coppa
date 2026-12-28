//! COP-310: the VARA and ARDOP host ports. Input: `<selector:u8><step:u8><bytes>`.
//! Every input goes through the command parsers and the ARDOP frame codec; the
//! selector then picks one real connection handler (VARA command, ARDOP command
//! or ARDOP data), which reads the bytes over loopback TCP in `step`-byte writes.
#![no_main]
use coppa_host::ardop::frame::{decode_tnc_frame, read_host_frame, MAX_FRAME};
use coppa_host::ardop::{self, ArdopCommand};
use coppa_host::vara::{self, RigMode, VaraCommand};
use libfuzzer_sys::fuzz_target;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

thread_local! {
    static RT: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
}

fuzz_target!(|data: &[u8]| {
    let (&selector, rest) = data.split_first().unwrap_or((&0, &[]));
    let (&step, bytes) = rest.split_first().unwrap_or((&1, &[]));
    if let Ok(text) = std::str::from_utf8(bytes) {
        for line in std::iter::once(text).chain(text.split(['\r', '\n'])) {
            let _ = VaraCommand::parse(line);
            let _ = ArdopCommand::parse(line);
            let _ = RigMode::parse(line);
        }
    }
    let _ = decode_tnc_frame(bytes);
    RT.with(|rt| {
        rt.block_on(async {
            let mut reader = bytes;
            while let Ok(payload) = read_host_frame(&mut reader).await {
                assert!(payload.len() <= MAX_FRAME);
            }
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (server, _) = listener.accept().await.unwrap();
            // Large enough that a handler never blocks on events: at most one per input byte.
            let (events, mut drain) = mpsc::channel(8192);
            let handler = match selector % 3 {
                0 => {
                    let (keep, responses) = vara::response_channel();
                    tokio::spawn(async move {
                        let _keep = keep;
                        let _ = vara::command::VaraCommandPort::handle_client(
                            server, 1, events, responses,
                        )
                        .await;
                    })
                }
                1 => {
                    let (keep, responses) = ardop::response_channel();
                    tokio::spawn(async move {
                        let _keep = keep;
                        let _ = ardop::command::handle_client(server, 1, events, responses).await;
                    })
                }
                _ => {
                    let (keep, outbound) = ardop::data_channel();
                    tokio::spawn(async move {
                        let _keep = keep;
                        let _ = ardop::data::handle_client(server, 1, events, outbound).await;
                    })
                }
            };
            for chunk in bytes.chunks(usize::from(step).max(1)) {
                if client.write_all(chunk).await.is_err() {
                    break;
                }
            }
            let _ = client.shutdown().await;
            let mut sink = Vec::new();
            let _ =
                tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut sink)).await;
            drop(client);
            tokio::time::timeout(Duration::from_secs(5), handler)
                .await
                .expect("handler returns after the client closes")
                .unwrap();
            while drain.try_recv().is_ok() {}
        })
    });
});
