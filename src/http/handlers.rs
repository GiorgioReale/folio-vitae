use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    Form,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{
        HeaderMap, HeaderValue, StatusCode, Uri,
        header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, HOST, ORIGIN, VARY},
    },
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use tracing::error;

use crate::app::{
    email::CvContactPayload,
    localization::{Language, Translations},
    render::{
        ContactFeedback, CvContactFormContext, render_cv_curriculum, render_cv_homepage,
        render_cv_pdf, render_error, render_main_homepage,
    },
    state::{AppState, SiteKind, SitePage},
};

struct ResolvedRequest {
    language: Language,
    site: SiteKind,
    path: String,
}

enum ResolveOutcome {
    Ready(ResolvedRequest),
    Respond(Response),
}

pub(crate) async fn homepage(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let resolved = match resolve_request(&state, &headers, &uri, SitePage::Home, None) {
        ResolveOutcome::Ready(resolved) => resolved,
        ResolveOutcome::Respond(response) => return response,
    };

    let site = resolved.site;
    let language = resolved.language.clone();
    let path = resolved.path.clone();
    render_html_page_refreshing(state, StatusCode::OK, move |state| match site {
        SiteKind::Main => render_main_homepage(state, &language, &path),
        SiteKind::Cv => render_cv_homepage(state, &language, &path),
    })
    .await
}

pub(crate) async fn curriculum(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let resolved =
        match resolve_request(&state, &headers, &uri, SitePage::Curriculum, Some(SiteKind::Cv)) {
            ResolveOutcome::Ready(resolved) => resolved,
            ResolveOutcome::Respond(response) => return response,
        };

    let language = resolved.language.clone();
    let path = resolved.path.clone();
    render_html_page_refreshing(state, StatusCode::OK, move |state| {
        render_cv_curriculum(state, None, &language, &path)
    })
    .await
}

pub(crate) async fn curriculum_pdf(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let resolved = match resolve_request(
        &state,
        &headers,
        &uri,
        SitePage::CurriculumPdf,
        Some(SiteKind::Cv),
    ) {
        ResolveOutcome::Ready(resolved) => resolved,
        ResolveOutcome::Respond(response) => return response,
    };

    if let Some(bytes) = state.cached_cv_pdf(&resolved.language) {
        return pdf_response(&state, &resolved.language, bytes);
    }

    // Own the single-flight guard inside spawn_blocking so request timeouts cannot
    // drop it while PDF work continues (which would allow overlapping renders).
    let render_lock = state.pdf_render_lock(&resolved.language);
    let guard = render_lock.lock_owned().await;

    if let Some(bytes) = state.cached_cv_pdf(&resolved.language) {
        return pdf_response(&state, &resolved.language, bytes);
    }

    let render_state = state.clone();
    let render_language = resolved.language.clone();
    let bytes = match tokio::task::spawn_blocking(move || {
        let _guard = guard;
        render_state.refresh_localizations_if_needed();
        let bytes = render_cv_pdf(&render_state, &render_language)?;
        let bytes = Arc::new(bytes);
        render_state.store_cv_pdf(render_language.clone(), Arc::clone(&bytes));
        Ok::<Arc<Vec<u8>>, StatusCode>(bytes)
    })
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(status)) => return status.into_response(),
        Err(error) => {
            error!(error = %error, "pdf render task failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        },
    };
    pdf_response(&state, &resolved.language, bytes)
}

fn pdf_response(state: &AppState, language: &Language, bytes: Arc<Vec<u8>>) -> Response {
    let disposition = match state.resources_for(language) {
        Ok(resources) => crate::app::pdf::content_disposition(
            &resources.data.person.first_name,
            &resources.data.person.last_name,
            language.as_code(),
        ),
        Err(error) => {
            error!(error = ?error, "Failed to load the CV name for the PDF filename");
            "attachment; filename=\"cv.pdf\"".to_string()
        },
    };
    let disposition = HeaderValue::from_str(&disposition)
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"cv.pdf\""));

    (
        [
            (CONTENT_TYPE, HeaderValue::from_static("application/pdf")),
            (CONTENT_DISPOSITION, disposition),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-cache")),
        ],
        Bytes::from_owner(SharedBytes(bytes)),
    )
        .into_response()
}

struct SharedBytes<T>(T);

impl AsRef<[u8]> for SharedBytes<Arc<Vec<u8>>> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl AsRef<[u8]> for SharedBytes<Arc<str>> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CvContactForm {
    #[serde(rename = "full-name")]
    full_name: String,
    company: String,
    email: String,
    message: String,
}

const FULL_NAME_MIN: usize = 3;
const FULL_NAME_MAX: usize = 120;
const COMPANY_MIN: usize = 2;
const COMPANY_MAX: usize = 120;
const EMAIL_MIN: usize = 5;
const EMAIL_MAX: usize = 254;
const MESSAGE_MIN: usize = 10;
const MESSAGE_MAX: usize = 2_000;

pub(crate) async fn contact_cv(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<CvContactForm>,
) -> Response {
    let resolved =
        match resolve_request(&state, &headers, &uri, SitePage::Contact, Some(SiteKind::Cv)) {
            ResolveOutcome::Ready(resolved) => resolved,
            ResolveOutcome::Respond(response) => return response,
        };

    if !request_origin_is_allowed(&headers, &state) {
        return StatusCode::FORBIDDEN.into_response();
    }

    let client_ip = client_ip_for_rate_limit(&headers, addr.ip(), &state.trusted_proxies);
    if !state.contact_rate_limiter.check_and_record(client_ip) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }

    let form_data = FormData {
        full_name: normalize_field(&form.full_name, FULL_NAME_MAX),
        company: normalize_field(&form.company, COMPANY_MAX),
        email: normalize_field(&form.email, EMAIL_MAX),
        message: normalize_field(&form.message, MESSAGE_MAX),
    };

    let translations = match state.resources_for(&resolved.language) {
        Ok(resources) => resources.translations,
        Err(error) => {
            error!(error = ?error, "Failed to load translations for contact form");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        },
    };

    if let Some(error_feedback) = validate_form(&form_data, &translations) {
        let context = CvContactFormContext {
            full_name: form_data.full_name.value,
            company: form_data.company.value,
            email: form_data.email.value,
            message: form_data.message.value,
            feedback: Some(error_feedback),
        };

        let language = resolved.language.clone();
        let path = resolved.path.clone();
        return contact_html_response(state, StatusCode::BAD_REQUEST, move |state| {
            render_cv_curriculum(state, Some(context), &language, &path)
        })
        .await;
    }

    let payload = CvContactPayload {
        full_name: &form_data.full_name.value,
        company: &form_data.company.value,
        email: &form_data.email.value,
        message: &form_data.message.value,
    };

    let mailer = match &state.mailer {
        Some(mailer) => mailer,
        None => {
            let language = resolved.language.clone();
            let path = resolved.path.clone();
            return contact_html_response(state, StatusCode::NOT_FOUND, move |state| {
                render_error(state, SiteKind::Cv, StatusCode::NOT_FOUND, &path, &language)
            })
            .await;
        },
    };

    let to_override = state
        .resources_for(&resolved.language)
        .ok()
        .map(|resources| resources.data.contact.emails.resolved_cv().to_string());

    let (status, feedback) = match mailer.send_cv_contact(payload, to_override.as_deref()).await {
        Ok(_) => (
            StatusCode::OK,
            ContactFeedback {
                status: "success".to_string(),
                message: translations
                    .get_str(&["contact", "feedback_success"])
                    .unwrap_or_else(|| "Message sent successfully.".to_string()),
                field: None,
            },
        ),
        Err(error) => {
            error!(error = ?error, "Failed to send contact email");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                ContactFeedback {
                    status: "error".to_string(),
                    message: translations.get_str(&["contact", "feedback_error"]).unwrap_or_else(
                        || {
                            "There was an error sending the message. Please try again later."
                                .to_string()
                        },
                    ),
                    field: None,
                },
            )
        },
    };

    let succeeded = feedback.status == "success";
    let context = CvContactFormContext {
        full_name: if succeeded { String::new() } else { form_data.full_name.value },
        company: if succeeded { String::new() } else { form_data.company.value },
        email: if succeeded { String::new() } else { form_data.email.value },
        message: if succeeded { String::new() } else { form_data.message.value },
        feedback: Some(feedback),
    };

    let language = resolved.language.clone();
    let path = resolved.path.clone();
    contact_html_response(state, status, move |state| {
        render_cv_curriculum(state, Some(context), &language, &path)
    })
    .await
}

async fn contact_html_response<F>(state: AppState, status: StatusCode, render: F) -> Response
where
    F: FnOnce(&AppState) -> Result<Arc<str>, StatusCode> + Send + 'static,
{
    let mut response = render_html_page_refreshing(state, status, render).await;
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

pub(crate) async fn robots(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let (language, _, _) = state.language_from_path(uri.path());

    let Some(site) = site_from_host(&headers, &state) else {
        return site_not_available(&state, uri.path(), &language);
    };
    let body = match site {
        SiteKind::Main => &state.main_static.robots,
        SiteKind::Cv => &state.cv_static.robots,
    };

    (
        [(CONTENT_TYPE, "text/plain; charset=utf-8")],
        Bytes::from_owner(SharedBytes(Arc::clone(body))),
    )
        .into_response()
}

pub(crate) async fn sitemap(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let (language, _, _) = state.language_from_path(uri.path());

    let Some(site) = site_from_host(&headers, &state) else {
        return site_not_available(&state, uri.path(), &language);
    };
    let body = match site {
        SiteKind::Main => &state.main_static.sitemap,
        SiteKind::Cv => &state.cv_static.sitemap,
    };

    (
        [(CONTENT_TYPE, "application/xml; charset=utf-8")],
        Bytes::from_owner(SharedBytes(Arc::clone(body))),
    )
        .into_response()
}

pub(crate) async fn manifest(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let (language, _, _) = state.language_from_path(uri.path());

    let Some(site) = site_from_host(&headers, &state) else {
        return site_not_available(&state, uri.path(), &language);
    };
    let body = match site {
        SiteKind::Main => &state.main_static.manifest,
        SiteKind::Cv => &state.cv_static.manifest,
    };

    (
        [(CONTENT_TYPE, "application/manifest+json")],
        Bytes::from_owner(SharedBytes(Arc::clone(body))),
    )
        .into_response()
}

pub(crate) async fn security_txt(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let (language, _, _) = state.language_from_path(uri.path());

    let Some(site) = site_from_host(&headers, &state) else {
        return site_not_available(&state, uri.path(), &language);
    };
    let body = match site {
        SiteKind::Main => &state.main_static.security_txt,
        SiteKind::Cv => &state.cv_static.security_txt,
    };

    (
        [(CONTENT_TYPE, "text/plain; charset=utf-8")],
        Bytes::from_owner(SharedBytes(Arc::clone(body))),
    )
        .into_response()
}

pub(crate) async fn not_found(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Some(redirect) = redirect_missing_language(&state, &headers, &uri) {
        return redirect;
    }

    not_found_response(&state, &headers, uri.path())
}

fn resolve_request(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    page: SitePage,
    required_site: Option<SiteKind>,
) -> ResolveOutcome {
    if let Some(response) = reject_unknown_page(state, headers, uri, page) {
        return ResolveOutcome::Respond(response);
    }

    if let Some(redirect) = redirect_missing_language(state, headers, uri) {
        return ResolveOutcome::Respond(redirect);
    }

    let (language, _, _) = state.language_from_path(uri.path());

    let Some(site) = site_from_host(headers, state) else {
        return ResolveOutcome::Respond(site_not_available(state, uri.path(), &language));
    };

    if let Some(required_site) = required_site
        && site != required_site
    {
        return ResolveOutcome::Respond(html_status_response(
            StatusCode::NOT_FOUND,
            render_error(state, SiteKind::Main, StatusCode::NOT_FOUND, uri.path(), &language),
        ));
    }

    if !state.language_has_site(&language, site) {
        return ResolveOutcome::Respond(html_status_response(
            StatusCode::NOT_FOUND,
            render_error(state, site, StatusCode::NOT_FOUND, uri.path(), &language),
        ));
    }

    ResolveOutcome::Ready(ResolvedRequest { language, site, path: uri.path().to_string() })
}

fn reject_unknown_page(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    page: SitePage,
) -> Option<Response> {
    if state.path_matches_page(uri.path(), page) {
        return None;
    }

    Some(not_found_response(state, headers, uri.path()))
}

fn not_found_response(state: &AppState, headers: &HeaderMap, path: &str) -> Response {
    let (language, _, _) = state.language_from_path(path);
    let site = site_from_host(headers, state).or_else(|| fallback_site(state));

    match site {
        Some(site) => html_status_response(
            StatusCode::NOT_FOUND,
            render_error(state, site, StatusCode::NOT_FOUND, path, &language),
        ),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

struct NormalizedField {
    value: String,
    len: usize,
}

struct FormData {
    full_name: NormalizedField,
    company: NormalizedField,
    email: NormalizedField,
    message: NormalizedField,
}

fn normalize_field(value: &str, max_len: usize) -> NormalizedField {
    let trimmed = value.trim();
    let len = trimmed.chars().count();
    let value = trimmed.chars().take(max_len).collect();

    NormalizedField { value, len }
}

fn field_feedback(
    translations: &Translations,
    field: &str,
    key: &str,
    fallback: &str,
) -> ContactFeedback {
    ContactFeedback {
        status: "error".to_string(),
        message: translations.get_str(&["validation", key]).unwrap_or_else(|| fallback.to_string()),
        field: Some(field.to_string()),
    }
}

fn validate_form(form: &FormData, translations: &Translations) -> Option<ContactFeedback> {
    if form.full_name.value.is_empty() {
        return Some(field_feedback(
            translations,
            "full-name",
            "full_name_required",
            "Enter your full name.",
        ));
    }

    if !(FULL_NAME_MIN..=FULL_NAME_MAX).contains(&form.full_name.len) {
        return Some(field_feedback(
            translations,
            "full-name",
            "full_name_length",
            "Full name must be between 3 and 120 characters.",
        ));
    }

    if form.company.value.is_empty() {
        return Some(field_feedback(
            translations,
            "company",
            "company_required",
            "Enter the company name.",
        ));
    }

    if !(COMPANY_MIN..=COMPANY_MAX).contains(&form.company.len) {
        return Some(field_feedback(
            translations,
            "company",
            "company_length",
            "Company name must be between 2 and 120 characters.",
        ));
    }

    if form.email.value.is_empty() {
        return Some(field_feedback(
            translations,
            "email",
            "email_required",
            "Enter your email address.",
        ));
    }

    if !(EMAIL_MIN..=EMAIL_MAX).contains(&form.email.len) || !email_is_valid(&form.email.value) {
        return Some(field_feedback(
            translations,
            "email",
            "email",
            "Please enter a valid email address.",
        ));
    }

    if form.message.value.is_empty() {
        return Some(field_feedback(
            translations,
            "message",
            "message_required",
            "Enter a message.",
        ));
    }

    if !(MESSAGE_MIN..=MESSAGE_MAX).contains(&form.message.len) {
        return Some(field_feedback(
            translations,
            "message",
            "message_length",
            "Message must be between 10 and 2000 characters.",
        ));
    }

    None
}

#[cfg(feature = "smtp")]
fn email_is_valid(email: &str) -> bool {
    email.parse::<lettre::message::Mailbox>().is_ok()
}

#[cfg(not(feature = "smtp"))]
fn email_is_valid(email: &str) -> bool {
    email.contains('@') && email.contains('.')
}

fn redirect_missing_language(state: &AppState, headers: &HeaderMap, uri: &Uri) -> Option<Response> {
    let accept_language =
        headers.get(axum::http::header::ACCEPT_LANGUAGE).and_then(|value| value.to_str().ok());
    let site = site_from_host(headers, state);

    state.redirect_path_for_missing_language(uri.path(), accept_language, site).map(|mut target| {
        if let Some(query) = uri.query() {
            target.push('?');
            target.push_str(query);
        }

        // Must not be publicly cached: the target depends on Accept-Language.
        let mut response = Redirect::temporary(&target).into_response();
        let headers = response.headers_mut();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
        headers.insert(VARY, HeaderValue::from_static("accept-language"));
        response
    })
}

fn site_from_host(headers: &HeaderMap, state: &AppState) -> Option<SiteKind> {
    let snapshot = state.localization_snapshot();
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(':').next())
        .unwrap_or_default();

    if snapshot.cv_available && domain_list_contains(&snapshot.cv_domains, host) {
        return Some(SiteKind::Cv);
    }

    if snapshot.main_available && domain_list_contains(&snapshot.main_domains, host) {
        return Some(SiteKind::Main);
    }

    fallback_site(state)
}

fn domain_list_contains(domains: &[String], host: &str) -> bool {
    !host.is_empty() && domains.iter().any(|domain| domain.eq_ignore_ascii_case(host))
}

/// Resolve the client address used for contact-form rate limiting.
///
/// Only loopback and `TRUSTED_PROXIES` peers may supply `X-Forwarded-For`.
/// When trusted, the left-most hop is treated as the original client (typical
/// single reverse-proxy deployment). Untrusted peers always rate-limit on the
/// TCP peer address so clients cannot spoof the limiter key.
fn client_ip_for_rate_limit(
    headers: &HeaderMap,
    peer: IpAddr,
    trusted_proxies: &[IpAddr],
) -> IpAddr {
    let peer_is_trusted = peer.is_loopback() || trusted_proxies.contains(&peer);
    if !peer_is_trusted {
        return peer;
    }

    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .unwrap_or(peer)
}

fn request_origin_is_allowed(headers: &HeaderMap, state: &AppState) -> bool {
    if let Some(sec_fetch_site) =
        headers.get("sec-fetch-site").and_then(|value| value.to_str().ok())
        && sec_fetch_site.eq_ignore_ascii_case("cross-site")
    {
        return false;
    }

    let Some(origin) = headers.get(ORIGIN) else {
        return false;
    };

    let Some(origin) = origin.to_str().ok() else {
        return false;
    };
    let Some(origin_host) = host_from_origin(origin) else {
        return false;
    };

    // Require an operator-configured site domain. Do not authorize solely because
    // Host equals Origin (both are request-controlled and enable DNS-rebinding).
    let snapshot = state.localization_snapshot();
    domain_list_contains(&snapshot.main_domains, &origin_host)
        || domain_list_contains(&snapshot.cv_domains, &origin_host)
}

fn host_from_origin(origin: &str) -> Option<String> {
    let (_, remainder) = origin.split_once("://")?;

    if remainder.is_empty() || remainder.contains('/') || remainder.contains('?') {
        return None;
    }

    normalize_host_header(remainder)
}

fn normalize_host_header(value: &str) -> Option<String> {
    let host = value
        .trim()
        .trim_start_matches('[')
        .split(']')
        .next()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    (!host.is_empty()).then_some(host)
}

fn site_not_available(
    state: &AppState,
    page_url: &str,
    language: &crate::app::localization::Language,
) -> Response {
    if let Some(site) = fallback_site(state) {
        return html_status_response(
            StatusCode::NOT_FOUND,
            render_error(state, site, StatusCode::NOT_FOUND, page_url, language),
        );
    }

    StatusCode::NOT_FOUND.into_response()
}

/// Run HTML rendering on a blocking thread after a development localization refresh.
async fn render_html_page_refreshing(
    state: AppState,
    status: StatusCode,
    task: impl FnOnce(&AppState) -> Result<Arc<str>, StatusCode> + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(move || {
        state.refresh_localizations_if_needed();
        task(&state)
    })
    .await
    {
        Ok(Ok(html)) => html_response(status, html),
        Ok(Err(render_status)) => render_status.into_response(),
        Err(error) => {
            error!(error = %error, "html render task failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        },
    }
}

fn html_status_response(status: StatusCode, rendered: Result<Arc<str>, StatusCode>) -> Response {
    match rendered {
        Ok(html) => html_response(status, html),
        Err(render_status) => render_status.into_response(),
    }
}

fn html_response(status: StatusCode, html: Arc<str>) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"))],
        Bytes::from_owner(SharedBytes(html)),
    )
        .into_response()
}

fn fallback_site(state: &AppState) -> Option<SiteKind> {
    if state.site_available(state.default_site) {
        return Some(state.default_site);
    }

    if state.site_available(SiteKind::Main) {
        return Some(SiteKind::Main);
    }

    if state.site_available(SiteKind::Cv) {
        return Some(SiteKind::Cv);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        environment::Environment,
        localization::{Language, Localizations},
        rate_limit::ContactRateLimiter,
        state::{LocalizationState, StaticAssets},
    };
    use std::sync::{Arc, Mutex, RwLock};
    use tera::Tera;

    #[test]
    fn same_host_origin_is_allowed() {
        let headers = headers_with("cv.example.com:36547", "https://cv.example.com");

        assert!(request_origin_is_allowed(&headers, &app_state()));
    }

    #[test]
    fn configured_site_origin_is_allowed() {
        let headers = headers_with("127.0.0.1:36547", "https://cv.example.com");

        assert!(request_origin_is_allowed(&headers, &app_state()));
    }

    #[test]
    fn malformed_origin_is_rejected() {
        let headers = headers_with("cv.example.com", "not-a-valid-origin");

        assert!(!request_origin_is_allowed(&headers, &app_state()));
    }

    #[test]
    fn missing_origin_is_rejected() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, "cv.example.com".parse().unwrap());

        assert!(!request_origin_is_allowed(&headers, &app_state()));
    }

    #[test]
    fn cross_site_sec_fetch_is_rejected() {
        let mut headers = headers_with("cv.example.com", "https://cv.example.com");
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());

        assert!(!request_origin_is_allowed(&headers, &app_state()));
    }

    #[test]
    fn mixed_case_host_matches_configured_domain() {
        let headers = headers_with("CV.Example.com:36547", "https://cv.example.com");

        assert!(request_origin_is_allowed(&headers, &app_state()));
        assert_eq!(site_from_host(&headers, &app_state()), Some(SiteKind::Cv));
    }

    #[test]
    fn cross_site_origin_is_rejected() {
        let headers = headers_with("cv.example.com", "https://attacker.example");

        assert!(!request_origin_is_allowed(&headers, &app_state()));
    }

    #[test]
    fn matching_unconfigured_host_and_origin_are_rejected() {
        let headers = headers_with("attacker.example", "https://attacker.example");

        assert!(!request_origin_is_allowed(&headers, &app_state()));
    }

    #[test]
    fn rate_limit_uses_peer_ip_when_proxy_is_untrusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.10".parse().unwrap());
        let peer = IpAddr::from([198, 51, 100, 1]);

        assert_eq!(client_ip_for_rate_limit(&headers, peer, &[]), peer);
    }

    #[test]
    fn rate_limit_uses_forwarded_ip_from_loopback_proxy() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.10, 10.0.0.5".parse().unwrap());
        let peer = IpAddr::from([127, 0, 0, 1]);

        assert_eq!(
            client_ip_for_rate_limit(&headers, peer, &[]),
            IpAddr::from([203, 0, 113, 10])
        );
    }

    #[test]
    fn rate_limit_uses_forwarded_ip_from_configured_proxy() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.44".parse().unwrap());
        let peer = IpAddr::from([10, 0, 0, 5]);
        let trusted = [IpAddr::from([10, 0, 0, 5])];

        assert_eq!(
            client_ip_for_rate_limit(&headers, peer, &trusted),
            IpAddr::from([203, 0, 113, 44])
        );
    }

    #[test]
    fn rate_limit_falls_back_to_peer_when_forwarded_header_is_invalid() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "not-an-ip".parse().unwrap());
        let peer = IpAddr::from([127, 0, 0, 1]);

        assert_eq!(client_ip_for_rate_limit(&headers, peer, &[]), peer);
    }

    fn empty_static_assets() -> StaticAssets {
        StaticAssets {
            robots: Arc::from(""),
            sitemap: Arc::from(""),
            manifest: Arc::from(""),
            security_txt: Arc::from(""),
        }
    }

    fn headers_with(host: &str, origin: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, host.parse().unwrap());
        headers.insert(ORIGIN, origin.parse().unwrap());
        headers
    }

    fn app_state() -> AppState {
        let localization_state = Arc::new(LocalizationState {
            localizations: Localizations::new(),
            default_language: Language::new("en"),
            supported_languages: vec![Language::new("en")],
            language_names: std::collections::HashMap::new(),
            main_domains: vec!["main.example.com".to_string()],
            cv_domains: vec!["cv.example.com".to_string()],
            main_available: true,
            cv_available: true,
        });

        AppState {
            localization_state: Arc::new(RwLock::new(localization_state)),
            data_last_modified: Arc::new(RwLock::new(None)),
            localization_checked_at: Arc::new(Mutex::new(None)),
            tera: Arc::new(Tera::default()),
            main_static: Arc::new(empty_static_assets()),
            cv_static: Arc::new(empty_static_assets()),
            default_site: SiteKind::Cv,
            environment: Environment::Production,
            ports: crate::config::SitePorts::default(),
            asset_version: Arc::from(""),
            generator: Arc::from(""),
            mailer: None,
            show_credits: true,
            cv_pdf_cache: Arc::new(RwLock::new(std::collections::HashMap::new())),
            cv_pdf_locks: Arc::new(Mutex::new(std::collections::HashMap::new())),
            html_page_cache: Arc::new(RwLock::new(std::collections::HashMap::new())),
            contact_rate_limiter: Arc::new(ContactRateLimiter::default()),
            trusted_proxies: Arc::from([]),
        }
    }
}
