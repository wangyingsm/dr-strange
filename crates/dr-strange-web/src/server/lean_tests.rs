//! The auth gate against the Lean model of it (`verify/Drsg/Gate.lean`): the
//! same servers, requests, forwarded headers and guesses, and the same answers.

use super::*;
use crate::assets::{PageRequest, is_forwarded, may_inject_token};
use dr_strange_lean::{Rng, agree, cases, hex};

/// Origins on loopback.
const LOOPBACK_ORIGINS: [&str; 4] = [
    "http://127.0.0.1:7700",
    "http://localhost:5173",
    "http://[::1]:7700",
    "https://localhost",
];
/// The origin an operator may list.
const PUBLIC_ORIGIN: &str = "https://graph.example.com";
/// Origins no server lists.
const FOREIGN_ORIGINS: [&str; 6] = [
    "null",
    "https://evil.example",
    "http://localhost.evil.example",
    "http://127.0.0.1.evil.example:7700",
    "https://graph.example.com.evil.example",
    "http://192.168.1.20:7700",
];
/// The headers a proxy adds.
const FORWARDED: [&str; 6] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-real-ip",
    "via",
];
/// `Host` values that name this machine, then ones that do not.
const HOSTS: [[&str; 4]; 2] = [
    ["127.0.0.1:7700", "localhost", "[::1]:7700", "localhost:80"],
    [
        "graph.example.com",
        "localhost.evil.example",
        "192.168.1.20:7700",
        "",
    ],
];
/// Peers on loopback, then ones that are not.
const PEERS: [[&str; 3]; 2] = [
    ["127.0.0.1", "::1", "127.8.8.8"],
    ["192.168.1.20", "2001:db8::1", "0.0.0.0"],
];
/// Addresses a forwarded entry may name; the oracle parses the same ones.
const CLIENTS: [&str; 6] = [
    "10.0.0.1",
    "203.0.113.9",
    "2001:db8::7",
    "2001:db8::1:0:0:7",
    "::ffff:203.0.113.9",
    "127.0.0.1",
];

fn coin(rng: &mut Rng) -> bool {
    rng.below(2) == 0
}

fn pick<'a>(rng: &mut Rng, from: &[&'a str]) -> &'a str {
    from[rng.below(from.len() as u64) as usize]
}

fn bit(b: bool) -> char {
    if b { '1' } else { '0' }
}

fn verdict(b: bool) -> String {
    if b { "ok" } else { "err" }.into()
}

/// A short token, so that two often agree or differ in one byte.
fn token(rng: &mut Rng) -> String {
    (0..rng.below(4))
        .map(|_| ['a', 'b'][rng.below(2) as usize])
        .collect()
}

/// A token, or none, as the oracle reads it.
fn word(token: Option<&str>) -> String {
    token.map_or("none".into(), |t| hex(t.as_bytes()))
}

/// Sets one of a proxy's headers half the time, and says whether it did.
fn maybe_forwarded(rng: &mut Rng, headers: &mut HeaderMap) -> bool {
    let forwarded = coin(rng);
    if forwarded {
        headers.insert(pick(rng, &FORWARDED), "x".parse().unwrap());
    }
    assert_eq!(is_forwarded(headers), forwarded);
    forwarded
}

/// Who is admitted, whether the server starts, and what the page carries.
fn admission(rng: &mut Rng, requests: &mut Vec<String>, rust: &mut Vec<String>) {
    let (bind, listed, follow) = (coin(rng), coin(rng), coin(rng));
    let set = coin(rng).then(|| token(rng));
    let origins = AllowedOrigins::of(if listed {
        vec!["http://localhost:5173".into(), PUBLIC_ORIGIN.into()]
    } else {
        Vec::new()
    });
    let shared = SharedToken::new(set.clone()).bound_to_loopback(bind);
    let addr = if bind { "127.0.0.1:0" } else { "0.0.0.0:0" };
    let server = format!(
        "{} {} {} {}",
        bit(bind),
        word(set.as_deref()),
        bit(follow),
        bit(listed)
    );

    requests.push(format!("starts {server}"));
    rust.push(verdict(
        check_bind_policy(
            addr.parse().unwrap(),
            shared.is_configured(),
            origins.has_network_origins(),
        )
        .is_ok(),
    ));

    let mut headers = HeaderMap::new();
    let forwarded = maybe_forwarded(rng, &mut headers);
    let (peers, hosts) = (PEERS[rng.below(2) as usize], HOSTS[rng.below(2) as usize]);
    let page = PageRequest {
        bind_is_loopback: bind,
        page_token: coin(rng),
        network_origins: origins.has_network_origins(),
        peer: Some(pick(rng, &peers).parse::<IpAddr>().unwrap()),
        host: Some(pick(rng, &hosts)),
        forwarded,
    };
    requests.push(format!(
        "page {server} {} {} {} {}",
        bit(page.page_token),
        bit(forwarded),
        bit(PEERS[0].iter().any(|p| page.peer == p.parse().ok())),
        bit(HOSTS[0].iter().any(|h| page.host == Some(h)))
    ));
    rust.push(verdict(may_inject_token(page)));

    let (class, origin) = match rng.below(5) {
        0 => ("absent", None),
        1 | 2 => ("loopback", Some(pick(rng, &LOOPBACK_ORIGINS))),
        3 if listed => ("network", Some(PUBLIC_ORIGIN)),
        3 => ("foreign", Some(PUBLIC_ORIGIN)),
        _ => ("foreign", Some(pick(rng, &FOREIGN_ORIGINS))),
    };
    if let Some(origin) = origin {
        headers.insert(header::ORIGIN, origin.parse().unwrap());
    }
    let bearer = coin(rng).then(|| token(rng));
    let in_header = coin(rng) && bearer.as_ref().is_some_and(|b| !b.is_empty());
    if in_header {
        let value = format!("Bearer {}", bearer.as_deref().unwrap());
        headers.insert(header::AUTHORIZATION, value.parse().unwrap());
    }
    let query = if in_header { None } else { bearer.clone() };
    let (access, name) = [
        (Access::Read, "read"),
        (Access::Write, "write"),
        (Access::Admin, "admin"),
    ][rng.below(3) as usize];
    let authorizer: Box<dyn Authorizer> = if follow {
        Box::new(ReadOnlyAuthorizer(shared))
    } else {
        Box::new(shared)
    };
    requests.push(format!(
        "admit {server} {name} {class} {} {}",
        bit(forwarded),
        word(bearer.as_deref())
    ));
    rust.push(verdict(
        credentials_of(&origins, bind, &headers, query)
            .is_some_and(|creds| authorizer.allows(access, &creds)),
    ));
}

/// Whether the replay routes answer.
#[cfg(feature = "replay")]
fn relayed(rng: &mut Rng, requests: &mut Vec<String>, rust: &mut Vec<String>) {
    let (peer, host, page) = (rng.below(2) as usize, rng.below(2) as usize, coin(rng));
    let mut request = Request::new(axum::body::Body::empty());
    let forwarded = maybe_forwarded(rng, request.headers_mut());
    let ip: IpAddr = pick(rng, &PEERS[peer]).parse().unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(std::net::SocketAddr::new(ip, 9)));
    let name = pick(rng, &HOSTS[host]);
    request
        .headers_mut()
        .insert(header::HOST, name.parse().unwrap());
    if page {
        let origin = pick(rng, &LOOPBACK_ORIGINS);
        request
            .headers_mut()
            .insert(header::ORIGIN, origin.parse().unwrap());
    }
    requests.push(format!(
        "relays {} {} {} {}",
        bit(peer == 0),
        bit(forwarded),
        bit(host == 0),
        if page { "loopback" } else { "absent" }
    ));
    rust.push(verdict(crate::replay::guard(&request).is_ok()));
}

/// An address as the oracle reads it: its version and its bits as a number.
fn number(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => format!("4:{}", v4.to_bits()),
        IpAddr::V6(v6) => format!("6:{}", v6.to_bits()),
    }
}

/// The block an address is counted in, near the mapped range as often as not.
fn block(rng: &mut Rng, requests: &mut Vec<String>, rust: &mut Vec<String>) {
    let mut word = || rng.below(1 << 32) as u32;
    let [a, b, c, d] = [word(), word(), word(), word()].map(u128::from);
    let ip: IpAddr = match rng.below(5) {
        0 => std::net::Ipv4Addr::from_bits(d as u32).into(),
        1 => std::net::Ipv6Addr::from_bits(0xffff << 32 | d).into(),
        2 => std::net::Ipv6Addr::from_bits(0xfffe << 32 | c << rng.below(66) | d).into(),
        3 => {
            std::net::Ipv6Addr::from_bits(u128::from(rng.below(3)) << 64 | 0xffff << 32 | d).into()
        }
        _ => std::net::Ipv6Addr::from_bits(a << 96 | b << 64 | c << 32 | d).into(),
    };
    requests.push(format!("block {}", number(ip)));
    rust.push(number(throttle_block(ip)));
}

/// Which address a guess is counted against.
fn counted(rng: &mut Rng, requests: &mut Vec<String>, rust: &mut Vec<String>) {
    let class = rng.below(2) as usize;
    let mut peer: IpAddr = pick(rng, &PEERS[class]).parse().unwrap();
    if let IpAddr::V4(v4) = peer
        && coin(rng)
    {
        peer = v4.to_ipv6_mapped().into();
    }
    let mut headers = HeaderMap::new();
    let mut words = Vec::new();
    for _ in 0..rng.below(4) {
        let line = (0..rng.below(4))
            .map(|_| {
                let entry = match rng.below(6) {
                    0 => "unknown",
                    1 => "",
                    2 => "10.0.0.1:80",
                    _ => pick(rng, &CLIENTS),
                };
                format!(
                    "{}{entry}{}",
                    pick(rng, &["", " ", "\t"]),
                    pick(rng, &["", " "])
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        words.push(hex(line.as_bytes()));
        headers.append("x-forwarded-for", line.parse().unwrap());
    }
    requests.push(
        format!(
            "counted {} {} {}",
            bit(class == 0),
            number(peer),
            words.join(" ")
        )
        .trim_end()
        .to_string(),
    );
    rust.push(number(throttle_key(peer, &headers)));
}

/// What each of a run of presented tokens meets, as `auth_throttle` asks.
fn guesses(rng: &mut Rng, requests: &mut Vec<String>, rust: &mut Vec<String>) {
    let (limiter, start) = (FailedAuthLimiter::new(), Instant::now());
    let (mut now, mut words, mut met) = (0, Vec::new(), Vec::new());
    for _ in 0..60 {
        now += match rng.below(8) {
            0..=2 => 0,
            3 => 1,
            4 => 999 + rng.below(3),
            5 => rng.below(10_000),
            6 => rng.below(400_000),
            _ => 299_999 + rng.below(3),
        };
        let (peer, right) = (rng.below(3), rng.below(20) == 0);
        words.push(format!("{peer}:{now}:{}", bit(right)));
        let ip = IpAddr::from([10, 0, 0, peer as u8]);
        let at = start + Duration::from_millis(now);
        met.push(if let Some(wait) = limiter.locked_for(ip, at) {
            format!("l{}", wait.as_millis())
        } else if right {
            limiter.succeeded(ip);
            "p".into()
        } else {
            limiter
                .failed(ip, at)
                .map_or("w".into(), |wait| format!("t{}", wait.as_millis()))
        });
    }
    requests.push(format!("guesses {}", words.join(" ")));
    rust.push(met.join(" "));
}

#[test]
fn with_the_lean_model() {
    let mut rng = Rng::seeded(0x6761_7465);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        admission(&mut rng, &mut requests, &mut rust);
        #[cfg(feature = "replay")]
        relayed(&mut rng, &mut requests, &mut rust);
        counted(&mut rng, &mut requests, &mut rust);
        block(&mut rng, &mut requests, &mut rust);
    }
    for _ in 0..cases(20_000) / 20 {
        guesses(&mut rng, &mut requests, &mut rust);
    }
    agree(&requests, &rust);
}
