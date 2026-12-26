use super::*;
use crate::auth::{digest, random_token, set_cookie};
use axum::{
    http::{HeaderMap, Method},
    response::Redirect,
};

const CHALLENGE: &str = "__Host-hoot-preview-login";
const SESSION: &str = "__Host-hoot-preview";
const REDEEM: &str = "/_hoot/redeem";
/// Starts the sign-in on a Tailscale port. The preview's ID follows, so an old
/// link never opens the app that uses the port now.
pub(super) const OPEN: &str = "/_hoot/open/";

#[derive(Default)]
pub(super) struct Viewers {
    tickets: HashMap<String, (String, String, Instant)>,
    sessions: HashMap<String, String>,
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter_map(|(key, value)| (key == name).then_some(value));
    let value = values.next()?;
    (values.next().is_none() && value.len() == 43).then_some(value)
}

impl Manager {
    // The existing dashboard OIDC state and nonce are single use. Bind the
    // signed nonce to the preview and a digest of its separate browser cookie.
    pub(crate) fn nonce(&self, value: &str) -> Option<String> {
        let (id, hash) = value.split_once('.')?;
        self.get(id)?;
        (hash.len() == 43
            && hash
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .then(|| format!("preview.{id}.{hash}.{}", random_token()))
    }

    pub(crate) async fn ticket(
        &self,
        app: &App,
        nonce: &str,
        team: &str,
        actor: &str,
    ) -> Option<String> {
        let (id, rest) = nonce.strip_prefix("preview.")?.split_once('.')?;
        let (hash, _) = rest.split_once('.')?;
        let grant = self.get(id)?;
        if team != grant.job.team_id || !grant.authorize(app, actor).await {
            return None;
        }
        let ticket = random_token();
        let mut viewers = grant.viewers.lock().unwrap();
        viewers
            .tickets
            .retain(|_, (_, _, until)| *until > Instant::now());
        if viewers.tickets.len() >= 128 {
            return None;
        }
        viewers.tickets.insert(
            ticket.clone(),
            (
                hash.into(),
                actor.into(),
                Instant::now() + Duration::from_secs(30),
            ),
        );
        Some(format!("{}{REDEEM}?ticket={ticket}", grant.origin))
    }
}

impl Grant {
    /// Every port of one hostname shares its cookies, so name the port.
    fn cookie_name(&self, base: &str) -> String {
        match &self.slot {
            Some(slot) => format!("{base}-{}", slot.port),
            None => base.into(),
        }
    }

    fn redeem(&self, req: &Request) -> Option<Response> {
        let ticket = req.uri().query()?.strip_prefix("ticket=")?;
        let challenge = self.cookie_name(CHALLENGE);
        let browser = cookie(req.headers(), &challenge)?;
        let mut viewers = self.viewers.lock().unwrap();
        let (expected, actor, until) = viewers.tickets.remove(ticket)?;
        if Instant::now() >= until
            || digest(&self.id, browser) != expected
            || viewers.sessions.len() >= 256
        {
            return None;
        }
        let raw = random_token();
        viewers.sessions.insert(digest(&self.id, &raw), actor);
        let mut response = Redirect::to("/").into_response();
        if self.slot.is_some() {
            // An earlier app on this port may have left data. Never add
            // "cookies": that would also clear the dashboard's.
            response.headers_mut().insert(
                "clear-site-data",
                HeaderValue::from_static("\"cache\", \"storage\""),
            );
        }
        set_cookie(&mut response, &challenge, "", 0);
        set_cookie(
            &mut response,
            &self.cookie_name(SESSION),
            &raw,
            self.deadline
                .saturating_duration_since(Instant::now())
                .as_secs() as u32,
        );
        Some(response)
    }

    fn viewer(&self, headers: &HeaderMap) -> Option<String> {
        let token = cookie(headers, &self.cookie_name(SESSION))?;
        self.viewers
            .lock()
            .unwrap()
            .sessions
            .get(&digest(&self.id, token))
            .cloned()
    }

    async fn begin(&self, app: &App) -> Response {
        if !matches!(timeout(CHECK, self.check(app, true)).await, Ok(Ok(()))) {
            return stopped();
        }
        let browser = random_token();
        let mut response = Redirect::to(&format!(
            "{}/auth/slack?preview={}.{}",
            app.config.public_url,
            self.id,
            digest(&self.id, &browser)
        ))
        .into_response();
        set_cookie(&mut response, &self.cookie_name(CHALLENGE), &browser, 300);
        response
    }
}

pub(super) async fn visit(app: &App, grant: Arc<Grant>, req: Request) -> Response {
    let denied = || StatusCode::FORBIDDEN.into_response();
    let path = req.uri().path();
    let get = req.method() == Method::GET;
    if path == REDEEM && get {
        if !matches!(timeout(CHECK, grant.check(app, true)).await, Ok(Ok(()))) {
            return stopped();
        }
        return grant.redeem(&req).unwrap_or_else(denied);
    }
    if grant.slot.is_some()
        && get
        && let Some(id) = path.strip_prefix(OPEN)
    {
        return if id != grant.id {
            stopped()
        } else if grant.viewer(req.headers()).is_some() {
            Redirect::to("/").into_response()
        } else {
            grant.begin(app).await
        };
    }
    if path.starts_with("/auth/")
        || path.starts_with("/_hoot")
        || !proxy::allowed(&req, &grant.origin)
    {
        return denied();
    }
    let Some(actor) = grant.viewer(req.headers()) else {
        if grant.slot.is_some() {
            return (
                StatusCode::FORBIDDEN,
                "Open this preview from its link in Slack.",
            )
                .into_response();
        }
        if !get
            || path != "/"
            || req.uri().query().is_some()
            || req.headers().contains_key(header::UPGRADE)
        {
            return denied();
        }
        return grant.begin(app).await;
    };
    if !grant.authorize(app, &actor).await {
        return if *grant.revoked.borrow() {
            stopped()
        } else {
            denied()
        };
    }
    let Ok(permit) = grant.streams.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    *grant.last.lock().unwrap() = Instant::now();
    proxy::forward(app, grant, actor, req, permit).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignore_parent_cookies_and_reject_ambiguous_sessions() {
        let token = random_token();
        let mut h = HeaderMap::new();
        h.insert(
            "cookie",
            format!("hoot-preview={token}; __Host-hoot-session={token}")
                .parse()
                .unwrap(),
        );
        assert!(cookie(&h, SESSION).is_none());
        h.append("cookie", format!("{SESSION}={token}").parse().unwrap());
        assert_eq!(cookie(&h, SESSION), Some(token.as_str()));
        h.append("cookie", format!("{SESSION}=bad").parse().unwrap());
        assert!(cookie(&h, SESSION).is_none());
    }
}
