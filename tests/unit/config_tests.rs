//! Unit tests for src/config.rs

use super::*;

// These tests read real paths ("www", "errors/404.html", ...) because
// `root` and `error_page` are validated against the filesystem at load
// time. `cargo test` runs with the crate root as the working
// directory, where those directories already exist for the shipped
// `config.conf`.

#[test]
fn single_server_single_port() {
    let text = "server {\n listen 8080;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(cfg.servers.len(), 1);
    assert_eq!(cfg.servers[0].ports, vec![8080]);
}

#[test]
fn multiple_servers_different_ports() {
    let text = "server {\n listen 8080;\n route / { root www; }\n}\n\
                 server {\n listen 8081;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(cfg.servers.len(), 2);
    assert_eq!(cfg.listen_targets().len(), 2);
}

#[test]
fn duplicate_port_in_same_block_is_rejected() {
    let text = "server {\n listen 8080;\n listen 8080;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(cfg.servers.len(), 0);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].message.contains("listed twice"));
}

#[test]
fn two_default_servers_on_same_host_port_conflict() {
    // Neither block sets server_name, so both would be "the default"
    // for 0.0.0.0:9090 - that is the ambiguous case that must be caught.
    let text = "server {\n listen 9090;\n route / { root www; }\n}\n\
                 server {\n listen 9090;\n route / { root www_vhost; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(
        cfg.servers.len(),
        1,
        "the second, conflicting block must be rejected"
    );
    assert_eq!(errors.len(), 1);
    assert!(errors[0].message.contains("conflicts"));
}

#[test]
fn different_server_names_on_same_port_do_not_conflict() {
    // This is virtual hosting, the feature the conflict check must not
    // break: two blocks sharing host:port but with different names.
    let text = "server {\n listen 8080;\n server_name a.test;\n route / { root www; }\n}\n\
                 server {\n listen 8080;\n server_name b.test;\n route / { root www_vhost; }\n}\n";
    let (cfg, errors) = parse(text);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(cfg.servers.len(), 2);
}

#[test]
fn bad_block_does_not_stop_the_good_ones() {
    let text = "server {\n listen 70000;\n route / { root www; }\n}\n\
                 server {\n listen 8080;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(cfg.servers.len(), 1, "the valid block must still run");
    assert_eq!(cfg.servers[0].ports, vec![8080]);
    assert_eq!(errors.len(), 1);
}

#[test]
fn invalid_root_path_is_rejected() {
    let text = "server {\n listen 8080;\n route / { root this/path/does/not/exist; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(cfg.servers.len(), 0);
    assert!(errors[0].message.contains("does not exist"));
}

#[test]
fn invalid_error_page_path_is_rejected() {
    let text =
        "server {\n listen 8080;\n error_page 404 no/such/file.html;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(cfg.servers.len(), 0);
    assert!(errors[0].message.contains("error page path"));
}

#[test]
fn body_size_zero_is_out_of_bounds() {
    let text = "server {\n listen 8080;\n client_max_body_size 0;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(cfg.servers.len(), 0);
    assert!(errors[0].message.contains("out of bounds"));
}

#[test]
fn body_size_absurdly_large_is_out_of_bounds() {
    let text =
        "server {\n listen 8080;\n client_max_body_size 999999999999;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(cfg.servers.len(), 0);
    assert!(errors[0].message.contains("out of bounds"));
}

#[test]
fn body_size_within_bounds_is_accepted() {
    let text = "server {\n listen 8080;\n client_max_body_size 2048;\n route / { root www; }\n}\n";
    let (cfg, errors) = parse(text);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(cfg.servers[0].client_max_body_size, 2048);
}

#[test]
fn route_without_root_or_redirect_is_rejected() {
    let text = "server {\n listen 8080;\n route /x { methods GET; }\n}\n";
    let (cfg, errors) = parse(text);
    assert_eq!(cfg.servers.len(), 0);
    assert!(
        errors[0]
            .message
            .contains("needs either a 'root' or a 'redirect'")
    );
}

#[test]
fn route_matching_picks_longest_prefix() {
    let text = "server {\n listen 8080;\n route / { root www; }\n route /gallery { root www/gallery; }\n}\n";
    let (cfg, errors) = parse(text);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let server = &cfg.servers[0];
    assert_eq!(
        server.match_route("/gallery/pic.png").unwrap().path,
        "/gallery"
    );
    assert_eq!(server.match_route("/other.html").unwrap().path, "/");
    assert_eq!(server.match_route("/galleryx").unwrap().path, "/");
}

#[test]
fn route_methods_default_to_get_only() {
    let text = "server {\n listen 8080;\n route / { root www; }\n}\n";
    let (cfg, _) = parse(text);
    let route = &cfg.servers[0].routes[0];
    assert!(route.allows(Method::Get));
    assert!(!route.allows(Method::Post));
    assert!(!route.allows(Method::Delete));
}

#[test]
fn route_methods_respect_configured_list() {
    let text =
        "server {\n listen 8080;\n route /uploads { methods GET POST DELETE; root www; }\n}\n";
    let (cfg, _) = parse(text);
    let route = &cfg.servers[0].routes[0];
    assert!(route.allows(Method::Get));
    assert!(route.allows(Method::Post));
    assert!(route.allows(Method::Delete));
}

#[test]
fn resolve_falls_back_to_first_server_as_default() {
    let text = "server {\n listen 8080;\n server_name a.test;\n route / { root www; }\n}\n\
                 server {\n listen 8080;\n server_name b.test;\n route / { root www_vhost; }\n}\n";
    let (cfg, errors) = parse(text);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let host: IpAddr = "0.0.0.0".parse().unwrap();
    // Exact server_name match picks the right block.
    assert_eq!(
        cfg.resolve(host, 8080, "b.test").unwrap().routes[0].root,
        Some(PathBuf::from("www_vhost"))
    );
    // Unknown Host falls back to the first-registered ("default") block.
    assert_eq!(
        cfg.resolve(host, 8080, "unknown.test").unwrap().routes[0].root,
        Some(PathBuf::from("www"))
    );
}
