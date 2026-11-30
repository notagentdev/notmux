#[tokio::test]
async fn local_cli_client_does_not_follow_redirects() {
    use axum::{Router, routing::post, response::Redirect};
    let router = Router::new().route("/", post(|| async {
        Redirect::temporary("http://127.0.0.1:1/credential-leak")
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service()).await.unwrap();
    });
    let status = tokio::task::spawn_blocking(move || {
        super::local_http_client().unwrap().post(url)
            .bearer_auth("dummy-local-proof")
            .timeout(std::time::Duration::from_secs(2))
            .send().unwrap().status()
    }).await.unwrap();
    assert_eq!(status, reqwest::StatusCode::TEMPORARY_REDIRECT);
    server.abort();
}
