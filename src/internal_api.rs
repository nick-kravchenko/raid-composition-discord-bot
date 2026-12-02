//! Backend → bot API on the internal port, plus probes. Never routed from the edge.
use std::sync::{Arc, atomic::Ordering};

use actix_web::{HttpRequest, HttpResponse, http::header, web};
use subtle::ConstantTimeEq;

use crate::gateway::Shared;

pub struct ApiState {
    pub shared: Arc<Shared>,
    pub token: String,
}

pub fn configure(config: &mut web::ServiceConfig) {
    config
        .route("/healthz", web::get().to(healthz))
        .route("/readyz", web::get().to(readyz))
        .route(
            "/internal/v1/servers/{guild_id}/resync",
            web::post().to(resync),
        );
}

async fn healthz() -> HttpResponse {
    HttpResponse::Ok().finish()
}

async fn readyz(state: web::Data<ApiState>) -> HttpResponse {
    if state.shared.ready.load(Ordering::SeqCst) {
        HttpResponse::Ok().finish()
    } else {
        HttpResponse::ServiceUnavailable().finish()
    }
}

pub fn authorized(req: &HttpRequest, token: &str) -> bool {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    !presented.is_empty() && bool::from(presented.as_bytes().ct_eq(token.as_bytes()))
}

async fn resync(
    state: web::Data<ApiState>,
    req: HttpRequest,
    path: web::Path<String>,
) -> HttpResponse {
    if !authorized(&req, &state.token) {
        return HttpResponse::Unauthorized().finish();
    }
    let Ok(guild_id) = path.parse::<u64>() else {
        return HttpResponse::BadRequest().finish();
    };
    if !state.shared.knows(guild_id) {
        return HttpResponse::NotFound().finish();
    }
    // A sync already running covers the request, so both cases are accepted.
    state.shared.syncer.queue(guild_id);
    HttpResponse::Accepted().finish()
}

#[cfg(test)]
mod tests {
    use actix_web::test::TestRequest;

    use super::authorized;

    #[test]
    fn requires_the_exact_bearer_token() {
        let token = "internal-token-at-least-32-bytes-long";
        let with = |value: &str| {
            TestRequest::default()
                .insert_header(("Authorization", value))
                .to_http_request()
        };
        assert!(authorized(&with(&format!("Bearer {token}")), token));
        assert!(!authorized(&with("Bearer wrong"), token));
        assert!(!authorized(&with(token), token));
        assert!(!authorized(
            &TestRequest::default().to_http_request(),
            token
        ));
    }

    mod endpoints {
        use std::{
            collections::HashSet,
            sync::{Arc, Mutex, atomic::AtomicBool, atomic::Ordering},
        };

        use actix_web::{App, http::StatusCode, test, web};
        use serenity::http::Http;

        use super::super::{ApiState, configure};
        use crate::{
            backend_client::BackendClient,
            gateway::{DiscordMembers, Shared},
            sync::Syncer,
        };

        const TOKEN: &str = "internal-token-at-least-32-bytes-long";

        fn state() -> web::Data<ApiState> {
            let backend = Arc::new(BackendClient::new("http://127.0.0.1:9", TOKEN));
            let shared = Arc::new(Shared {
                syncer: Syncer::new(
                    Arc::new(DiscordMembers {
                        http: Arc::new(Http::new("not-a-token")),
                    }),
                    backend.clone(),
                ),
                backend,
                guilds: Mutex::new(HashSet::from([42])),
                ready: AtomicBool::new(false),
            });
            web::Data::new(ApiState {
                shared,
                token: TOKEN.to_string(),
            })
        }

        #[actix_web::test]
        async fn readiness_follows_the_gateway() {
            let state = state();
            let app =
                test::init_service(App::new().app_data(state.clone()).configure(configure)).await;
            let probe = |uri: &'static str| test::TestRequest::get().uri(uri).to_request();

            assert_eq!(
                test::call_service(&app, probe("/healthz")).await.status(),
                StatusCode::OK
            );
            assert_eq!(
                test::call_service(&app, probe("/readyz")).await.status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
            state.shared.ready.store(true, Ordering::SeqCst);
            assert_eq!(
                test::call_service(&app, probe("/readyz")).await.status(),
                StatusCode::OK
            );
        }

        #[actix_web::test]
        async fn resync_needs_the_token_and_a_server_the_bot_is_in() {
            let app = test::init_service(App::new().app_data(state()).configure(configure)).await;
            let resync = |id: &str, token: Option<&str>| {
                let mut request =
                    test::TestRequest::post().uri(&format!("/internal/v1/servers/{id}/resync"));
                if let Some(token) = token {
                    request = request.insert_header(("Authorization", format!("Bearer {token}")));
                }
                request.to_request()
            };

            let status = |request| async { test::call_service(&app, request).await.status() };
            assert_eq!(status(resync("42", None)).await, StatusCode::UNAUTHORIZED);
            assert_eq!(
                status(resync("42", Some("wrong"))).await,
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                status(resync("x", Some(TOKEN))).await,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                status(resync("7", Some(TOKEN))).await,
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                status(resync("42", Some(TOKEN))).await,
                StatusCode::ACCEPTED
            );
            // A second request while the first sync runs is still accepted.
            assert_eq!(
                status(resync("42", Some(TOKEN))).await,
                StatusCode::ACCEPTED
            );
        }
    }
}
