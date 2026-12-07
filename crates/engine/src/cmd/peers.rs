//! Local-network sync with another computer: `peer.*` and `photo.downloadOriginal` (see
//! [`crate::peer_sync`]).

use serde_json::Value;

use super::{CommandSpec, always, bad, cmd, photo_ids, str_param};
use crate::Session;
use lightcraft_peer::peers::Content;

fn has_library(s: &Session) -> std::result::Result<(), String> {
    if s.library.is_some() { Ok(()) } else { Err("no library is open".into()) }
}

fn device<'a>(p: &'a Value, id: &str) -> crate::Result<&'a str> {
    str_param(p, "device")
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .ok_or_else(|| bad(id, "give `device` (a paired computer's name or fingerprint, from peer.info)"))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "peer.info", "Other Computers", [], None, "{} → {name, fingerprint, visible, port, nearby: [{instance, name, addresses}], paired: [{name, fingerprint, paired, content, auto, destination, address, lastSync, syncing}], pairing: [{id, name, fingerprint, code, waitingForYou, outcome}], reports}: this computer as others see it, the computers paired with it, pairings waiting for an answer, recent syncs", always, |s, _| s.peer_info()),
        cmd!(
            "peer.setName",
            "Name This Computer",
            [],
            None,
            "{name}: the name other computers show for this one (not its host name, unless you want it)",
            always,
            |s, p| {
                let name = str_param(p, "name").ok_or_else(|| bad("peer.setName", "give `name`"))?;
                s.peer_set_name(name)
            }
        ),
        cmd!(
            "peer.visible",
            "Pair a Computer",
            [],
            None,
            "{on: bool}: open this computer for pairing for two minutes (it listens and announces itself on the local network meanwhile), or close it → {visible, port, name, fingerprint}",
            always,
            |s, p| {
                let on = p.get("on").and_then(Value::as_bool).unwrap_or(true);
                s.peer_visible(on)
            }
        ),
        cmd!(
            "peer.pair",
            "Pair with Computer",
            [],
            None,
            "{address: host:port | instance (peer.info → nearby), wait?: bool} — start pairing with a computer open for pairing → {id, code, name, fingerprint}: check that both screens show the same code, then peer.confirmPair on both. `wait: false`: return at once; the code then shows in peer.info",
            always,
            |s, p| {
                let address = str_param(p, "address").map(str::trim).filter(|a| !a.is_empty());
                let instance = str_param(p, "instance").map(str::trim).filter(|a| !a.is_empty());
                let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
                s.peer_pair(address, instance, wait)
            }
        ),
        cmd!(
            "peer.confirmPair",
            "Confirm Pairing",
            [],
            None,
            "{accept: bool, id?, wait?: bool} — the codes match (accept) or not; both owners must accept. With `wait`, until the other answers → {id, paired, why?} or {waiting}",
            always,
            |s, p| {
                let accept =
                    p.get("accept").and_then(Value::as_bool).ok_or_else(|| bad("peer.confirmPair", "give `accept` (true when the codes match)"))?;
                let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
                s.peer_confirm(p.get("id").and_then(Value::as_u64), accept, wait)
            }
        ),
        cmd!(
            "peer.sync",
            "Sync Now",
            [],
            None,
            "{device, address?, wait?: bool} — sync the open library with a paired computer on this network: the changes each way (the newer change of each field wins; develop settings that give way stay in the History), then the smart previews or files this computer takes from it. `wait` (default true): until it ends → its report",
            has_library,
            |s, p| {
                let d = device(p, "peer.sync")?;
                let address = str_param(p, "address").map(str::trim).filter(|a| !a.is_empty());
                let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
                s.peer_sync(d, address, wait)
            }
        ),
        cmd!(
            "peer.listen",
            "Answer Other Computers",
            [],
            None,
            "{seconds, syncs?, visible?: bool} — listen for paired computers syncing with this one for `seconds` (at most 3600), or until `syncs` syncs ended; `visible` also takes pairing requests (a headless session's way to be synced with) → {syncs}",
            has_library,
            |s, p| {
                let seconds = p.get("seconds").and_then(Value::as_u64).unwrap_or(60);
                let visible = p.get("visible").and_then(Value::as_bool).unwrap_or(false);
                let syncs = p.get("syncs").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
                s.peer_listen(seconds, visible, syncs)
            }
        ),
        cmd!(
            "peer.set",
            "Computer Settings",
            [],
            None,
            "{device, name?, content?: catalogOnly | smartPreviews | originals, destination?: folder | null, auto?: bool} — rename a paired computer; what this computer takes from it besides the catalog (smart previews by default: every photo can be seen and edited, the files stay there); where its photos' files go (default: a folder in the library named after it); whether to sync whenever both are on the network",
            always,
            |s, p| {
                const C: &str = "peer.set";
                let d = device(p, C)?;
                let content = match str_param(p, "content") {
                    Some(c) => Some(Content::parse(c).ok_or_else(|| bad(C, "`content` is catalogOnly, smartPreviews or originals"))?),
                    None => None,
                };
                let destination = p.get("destination").map(|v| v.as_str().map(str::to_string));
                let d = d.to_string();
                s.peer_set(&d, str_param(p, "name"), content, destination, p.get("auto").and_then(Value::as_bool))
            }
        ),
        cmd!(
            "peer.forget",
            "Forget Computer",
            [],
            None,
            "{device} — this computer stops syncing with it and refuses it until it is paired again; what came from it stays",
            always,
            |s, p| {
                let d = device(p, "peer.forget")?.to_string();
                s.peer_forget(&d)
            }
        ),
        cmd!(
            "photo.downloadOriginal",
            "Download Original",
            [],
            None,
            "{ids?} — fetch the files of photos that have only their smart preview here from the paired computers that have them (now for those on the network, at the next sync for the others) → {asked, notYet, syncs}",
            has_library,
            |s, p| {
                let ids = photo_ids(p, "photo.downloadOriginal")?.unwrap_or_else(|| s.selected());
                s.download_originals(&ids)
            }
        ),
    ]
}
