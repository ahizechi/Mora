use super::*;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn callback(request: &str, port: u16) -> Option<String> {
    let mut lines = request.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    if first.next()? != "GET" {
        return None;
    }
    let target = first.next()?;
    if first.next()? != "HTTP/1.1" || first.next().is_some() {
        return None;
    }
    let hosts: Vec<_> = lines
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
        .collect();
    if hosts.len() != 1 || hosts[0].1.trim() != format!("127.0.0.1:{port}") {
        return None;
    }
    if !target.starts_with("/?") {
        return None;
    }
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let pairs: Vec<_> = url.query_pairs().collect();
    if pairs.iter().filter(|(k, _)| k == "success").count() != 1
        || !pairs.iter().any(|(k, v)| k == "success" && v == "true")
    {
        return None;
    }
    let codes: Vec<_> = pairs.iter().filter(|(k, _)| k == "code").collect();
    if codes.len() != 1 {
        return None;
    }
    let code = &codes[0].1;
    if code.is_empty() || code.len() > 2048 || code.chars().any(char::is_control) {
        return None;
    }
    Some(code.to_string())
}
const LOGIN_CANCELLED: &str = "cancelled";
fn proof() -> (String, String) {
    // Each relay token uses OS randomness. Two independent values yield 256 bits and a
    // verifier within RFC 7636's 43–128 unreserved-character bounds.
    let verifier = format!(
        "{}{}",
        streamshift_relay::gen_publish_token(),
        streamshift_relay::gen_publish_token()
    );
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}
#[cfg(windows)]
fn open(url: &str) -> Result<(), String> {
    if crate::shell_open(std::ffi::OsStr::new(url)) {
        Ok(())
    } else {
        Err("Could not open the default browser. Use a Streamlabs token instead.".into())
    }
}

impl Service {
    pub async fn login(self: &Arc<Self>) -> Result<(), String> {
        if self
            .login
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("Finish the open browser connection first.".into());
        }
        let result = self.begin_login().await;
        if result.is_err() {
            self.login.store(0, Ordering::SeqCst);
        }
        result
    }
    /// Ends a browser sign-in that is still waiting for Streamlabs. A callback that has
    /// already arrived finishes, so a token exchange is never cut off half way.
    pub async fn cancel_login(&self) -> Result<(), String> {
        self.login_cancel.notify_waiters();
        Ok(())
    }
    async fn begin_login(self: &Arc<Self>) -> Result<(), String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| "Cannot open the local Streamlabs sign-in callback.".to_string())?;
        let port = listener
            .local_addr()
            .map_err(|_| "Cannot read local sign-in port.".to_string())?
            .port();
        let (verifier, challenge) = proof();
        let mut url =
            reqwest::Url::parse("https://streamlabs.com/slobs/login").expect("fixed HTTPS URL");
        url.query_pairs_mut().extend_pairs([
            ("skip_splash", "true"),
            ("external", "electron"),
            ("tiktok", ""),
            ("force_verify", ""),
            ("origin", "slobs"),
            ("port", &port.to_string()),
            ("code_challenge", &challenge),
            ("code_flow", "true"),
        ]);
        open(url.as_str())?;
        self.await_callback(listener, port, verifier).await;
        Ok(())
    }
    /// Waits for the browser to come back with a code. Giving up leaves the account as it was,
    /// with the reason TikTok is off if there is one.
    pub(super) async fn await_callback(
        self: &Arc<Self>,
        listener: tokio::net::TcpListener,
        port: u16,
        verifier: String,
    ) {
        let (before, reason) = {
            let mut i = self.inner.lock().await;
            (
                std::mem::replace(&mut i.phase, "connecting"),
                i.error.take(),
            )
        };
        let service = self.clone();
        tokio::spawn(async move {
            let result=tokio::time::timeout(Duration::from_secs(180),async {
                loop {
                    let accepted=tokio::select! {
                        accepted=listener.accept()=>accepted,
                        _=service.login_cancel.notified()=>return Err(LOGIN_CANCELLED.to_string()),
                    };
                    let (mut socket,_)=accepted.map_err(|_|"Local sign-in callback closed.".to_string())?;
                    let mut bytes=Vec::new();
                    let read=tokio::time::timeout(Duration::from_secs(2),async {
                        loop {
                            let mut chunk=[0u8;1024];let n=socket.read(&mut chunk).await.ok()?;
                            if n==0 {return None;}bytes.extend_from_slice(&chunk[..n]);
                            if bytes.len()>8192 {return None;}
                            if bytes.ends_with(b"\r\n\r\n") {return String::from_utf8(bytes).ok();}
                        }
                    }).await.ok().flatten();
                    let code=read.as_deref().and_then(|r|callback(r,port));
                    let Some(code)=code else {
                        let _=socket.write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await;
                        continue;
                    };
                    #[derive(Deserialize)] struct Data {oauth_token:String}
                    #[derive(Deserialize)] struct Exchange {success:bool,data:Option<Data>}
                    let exchange:Result<Exchange,Failure>=service.client.json(service.client.request(reqwest::Method::GET,"/auth/data","").query(&[("code_verifier",verifier.as_str()),("code",code.as_str())])).await;
                    let result=match exchange {
                        Ok(Exchange {success:true,data:Some(data)})=>service.connect_token(data.oauth_token).await,
                        _=>Err("Streamlabs sign-in was not accepted. Try the browser again or use a token.".into()),
                    };
                    let success=result.is_ok();
                    let body=if success {"Connected. You can return to Mora."} else {"Connection failed. Return to Mora to try again."};
                    let reply=format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n{body}",body.len());
                    let _=tokio::time::timeout(Duration::from_secs(2),socket.write_all(reply.as_bytes())).await;
                    if success {return Ok::<_,String>(());}
                    // An unrelated/invalid code must not cancel the legitimate PKCE attempt.
                    service.inner.lock().await.error=result.err();
                }
            }).await;
            let mut i = service.inner.lock().await;
            let connected = matches!(&result, Ok(Ok(())));
            match &result {
                Ok(Ok(())) => {}
                Ok(Err(end)) if end == LOGIN_CANCELLED => i.error = reason,
                _ => i.error = Some("Streamlabs connection timed out. Connect again.".into()),
            }
            if i.phase == "connecting" {
                i.phase = if connected { "ready" } else { before };
            }
            service.login.store(0, Ordering::SeqCst);
        });
    }
}
// unit: login callback checks and PKCE with no TikTok account.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_requires_current_loopback_host_and_one_valid_code() {
        let request =
            |host: &str, path: &str| format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(
            callback(&request("127.0.0.1:1234", "/?success=true&code=abc"), 1234).as_deref(),
            Some("abc")
        );
        for (host, path) in [
            ("evil.test:1234", "/?success=true&code=abc"),
            ("127.0.0.1:1235", "/?success=true&code=abc"),
            ("127.0.0.1:1234", "/favicon.ico"),
            ("127.0.0.1:1234", "/?success=true&code=a&code=b"),
            ("127.0.0.1:1234", "/?success=false&code=abc"),
        ] {
            assert!(callback(&request(host, path), 1234).is_none());
        }
    }
    #[test]
    fn pkce_is_fresh_and_matches_sha256() {
        let (v, c) = proof();
        let (other, _) = proof();
        assert_ne!(v, other);
        assert!((43..=128).contains(&v.len()));
        assert_eq!(
            c,
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes()))
        );
    }
}
