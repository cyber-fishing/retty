#![no_main]

use libfuzzer_sys::fuzz_target;
use retty_net::{UpstreamProxy, links, relay};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = UpstreamProxy::parse(&text);
    let _ = relay::valid_node_id(&text);
    let _ = relay::valid_server_addr(&text);
    let _ = relay::normalize_server_addr(&text);

    for link in links::links_in(&text) {
        assert!(link.start <= link.end);
        assert!(link.end <= text.len());
        let target = links::classify(&link.url);
        let _ = links::rewrite(&target, 12345);
    }

    if let Some(&first) = data.first() {
        let _ = links::link_at(&text, usize::from(first));
    }
});
