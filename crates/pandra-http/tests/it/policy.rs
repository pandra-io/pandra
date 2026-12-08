//! The trust policy as the platform applies it: on macOS, the platform verifier unless a
//! variable names a certificate store.

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_trust_follows_c7_2() {
    use std::ffi::OsString;

    use pandra_fs::{EnvVars, NetworkMode};
    use pandra_http::NetPolicy;
    use pandra_test_support::{HttpResponse, TlsServer};

    let server = TlsServer::start(|_| HttpResponse::new(200));
    let get = |env: EnvVars| {
        let url = server.url("/");
        async move {
            let policy = NetPolicy::from_env(&env, NetworkMode::Online).expect("a policy");
            let client = reqwest::Client::builder()
                .tls_backend_preconfigured((*policy.tls_config()).clone())
                .no_proxy()
                .build()
                .expect("a client");
            client
                .get(url)
                .send()
                .await
                .map(|response| response.status().as_u16())
        }
    };
    let with_ca = EnvVars::from_vars([(
        OsString::from("SSL_CERT_FILE"),
        server.ca_file().into_os_string(),
    )]);
    assert_eq!(get(with_ca).await.expect("the test CA is trusted"), 200);
    assert!(
        get(EnvVars::default()).await.is_err(),
        "the platform verifier does not trust the test CA"
    );
}

/// What `bundle_roots` adds to the selection of trusted certificates, whose rows are
/// `trusted_certs_follow_c7_2`'s:
/// the keychain's roots when the platform verifier decides.
#[cfg(target_os = "macos")]
#[test]
fn macos_bundle_roots_follow_the_variables() {
    use std::ffi::OsString;

    use pandra_fs::EnvVars;
    use pandra_http::bundle_roots;
    use pandra_test_support::TEST_CA_PEM;
    use rustls_pki_types::CertificateDer;
    use rustls_pki_types::pem::PemObject as _;

    let test_ca = CertificateDer::from_pem_slice(TEST_CA_PEM).expect("the test CA");
    // An empty value counts as unset, so the keychain decides.
    let env = EnvVars::from_vars([(OsString::from("SSL_CERT_FILE"), OsString::new())]);
    let roots = bundle_roots(&env).expect("the keychain's roots");
    assert!(roots.len() > 1, "the keychain has roots: {}", roots.len());
    assert!(
        !roots.contains(&test_ca),
        "the test CA is not a keychain root"
    );
}

/// Pandra's own requests to a loopback host never go through a proxy, whatever `NO_PROXY`
/// says, as Go's proxy selection does for Docker and oras-go: a proxy cannot reach the user's
/// loopback, and plain HTTP to a local registry would carry its credentials to the proxy.
#[tokio::test]
async fn loopback_never_goes_through_a_proxy() {
    use std::ffi::OsString;

    use pandra_fs::{CancelToken, EnvVars, NetworkMode};
    use pandra_http::{HttpClient, NetPolicy, Request, RetryPolicy, TimeoutPolicy};
    use pandra_test_support::{HttpResponse, PlainServer};

    let proxy = PlainServer::start(|_| HttpResponse::new(502));
    let registry = PlainServer::start(|_| HttpResponse::new(200));
    let env = EnvVars::from_vars(
        [
            ("HTTP_PROXY", proxy.url("")),
            ("HTTPS_PROXY", proxy.url("")),
            ("ALL_PROXY", proxy.url("")),
            ("NO_PROXY", "elsewhere.example".to_owned()),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    let policy = NetPolicy::from_env(&env, NetworkMode::Online).expect("a policy");
    let retry = RetryPolicy {
        base_delay: std::time::Duration::ZERO,
        ..RetryPolicy::default()
    };
    let client = HttpClient::new(&policy, TimeoutPolicy::default(), retry).expect("a client");
    let url = registry.url("/v2/");
    let response = client
        .send(&Request::get(&url, 1024), &CancelToken::new())
        .await
        .expect("an answer");
    assert_eq!(response.status, 200);
    assert_eq!(registry.requests().len(), 1);
    assert!(
        proxy.requests().is_empty(),
        "the proxy saw the loopback request"
    );

    // `localhost` and `::1` are on the list too; the test servers listen on 127.0.0.1 only.
    let external = "https://registry.example/v2/";
    let refused = client
        .send(&Request::get(external, 1024), &CancelToken::new())
        .await;
    assert!(
        refused.is_err(),
        "the proxy refused the tunnel: {refused:?}"
    );
    let tunnels = proxy.requests();
    assert!(
        !tunnels.is_empty() && tunnels.iter().all(|r| r.method == "CONNECT"),
        "other hosts still go through the proxy: {tunnels:?}"
    );
}
