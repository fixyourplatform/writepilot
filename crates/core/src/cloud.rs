//! Cloud Rewrite: OpenAI, Anthropic or DeepSeek, off by default, only for
//! Rewrite and only under explicit consent bound to the provider and the address.
//!
//! Moved from the previous version of the program: the three APIs and
//! their default addresses, the address checks (https only, plain http only to a loopback address, no password, query
//! or fragment, no redirects), the checks of the answer (unfinished, refused, empty, longer than 100 000 characters,
//! `<think>`), the 2 MB answer limit, 90 s in all and 10 s to connect, and the error texts by HTTP status. What
//! changed: the answer is streamed (server-sent events) and every part of the text goes to the Rewrite window as it
//! comes ([`CloudClient::rewrite`]); the key is not kept in the settings but read from the user's file on every request
//! ([`CloudSettings::key_file`]) and never printed.
//!
//! The client takes only a [`RewriteRequest`] (built by [`crate::rewrite::build`], the user's text as data): suggestions,
//! Word Alternatives and synonyms have no cloud path.

use std::fmt;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::rewrite::RewriteRequest;

/// Most bytes of one answer.
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Most characters of the text of one answer.
pub const MAX_TEXT_CHARS: usize = 100_000;
/// The whole request, answer included.
pub const TIMEOUT: Duration = Duration::from_secs(90);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Most output tokens a request may ask for.
pub const MAX_OUTPUT_TOKENS: u32 = 32_768;
/// The Anthropic API version (the previous code; the current version on 2026-11-12,
/// <https://platform.claude.com/docs/en/api/versioning>).
pub const ANTHROPIC_VERSION: &str = "2026-10-21";
/// A key file larger than this is not a key.
const MAX_KEY_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    OpenAi,
    Anthropic,
    DeepSeek,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::OpenAi, Provider::Anthropic, Provider::DeepSeek];

    pub fn name(self) -> &'static str {
        match self {
            Provider::OpenAi => "OpenAI",
            Provider::Anthropic => "Anthropic",
            Provider::DeepSeek => "DeepSeek",
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Provider::OpenAi => "https://api.openai.com/v1",
            Provider::Anthropic => "https://api.anthropic.com/v1",
            Provider::DeepSeek => "https://api.deepseek.com",
        }
    }

    fn generation_path(self) -> &'static str {
        match self {
            Provider::OpenAi => "responses",
            Provider::Anthropic => "messages",
            Provider::DeepSeek => "chat/completions",
        }
    }
}

/// Settings of cloud Rewrite. The consent is bound to the provider and the address: changing either through
/// [`CloudSettings::set_provider`] or [`CloudSettings::set_base_url`] withdraws it.
///
/// Kept in the settings file of the application (`crate::settings`, field `cloud`) with the consent as it was given
/// (provider and address); the key is not among the fields, only the path of the user's file with it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudSettings {
    /// Off by default: Rewrite goes to the local model.
    pub enabled: bool,
    provider: Provider,
    /// Empty = the provider's default address.
    base_url: String,
    /// The model id, given by the user.
    pub model: String,
    /// The file the user keeps the key in; the key is read from it on every request.
    pub key_file: Option<PathBuf>,
    /// Anthropic only, optional: `anthropic-workspace-id`.
    pub workspace_id: String,
    consent: Option<(Provider, String)>,
}

impl CloudSettings {
    pub fn provider(&self) -> Provider {
        self.provider
    }

    /// The address requests go to.
    pub fn base_url(&self) -> &str {
        let b = self.base_url.trim();
        if b.is_empty() {
            self.provider.default_base_url()
        } else {
            b
        }
    }

    /// Another provider: its default address and no consent.
    pub fn set_provider(&mut self, provider: Provider) {
        if provider != self.provider {
            self.provider = provider;
            self.base_url.clear();
            self.consent = None;
        }
    }

    /// Another address (empty = the default one): the consent is withdrawn if the address changes.
    pub fn set_base_url(&mut self, url: &str) {
        let before = self.base_url().to_string();
        self.base_url = url.trim().to_string();
        if normalized(self.base_url()) != normalized(&before) {
            self.consent = None;
        }
    }

    /// The Rewrite model is this cloud model: choosing it with a key is the permission to send Rewrite
    /// text to this provider at this address, recorded in the same step. `base_url` empty = the provider's default.
    pub fn choose_cloud(&mut self, provider: Provider, base_url: &str, model: &str, key_file: PathBuf) {
        self.set_provider(provider);
        self.set_base_url(base_url);
        self.model = model.trim().to_string();
        self.key_file = Some(key_file);
        self.enabled = true;
        self.give_consent();
    }

    /// The Rewrite model is the local one (the default): the permission is withdrawn.
    pub fn choose_local(&mut self) {
        self.enabled = false;
        self.consent = None;
    }

    /// Rewrite goes to the cloud: a cloud model is chosen and its permission holds for the current provider and
    /// address. Changing either brings Rewrite back to the local model until the cloud is chosen again.
    pub fn cloud_chosen(&self) -> bool {
        self.enabled && self.has_consent()
    }

    /// The user agreed to «Send Rewrite text to the chosen provider» ([`CloudSettings::consent_text_en`]).
    pub fn give_consent(&mut self) {
        self.consent = Some((self.provider, normalized(self.base_url()).to_string()));
    }

    pub fn withdraw_consent(&mut self) {
        self.consent = None;
    }

    /// The consent holds for the current provider and address.
    pub fn has_consent(&self) -> bool {
        self.consent
            .as_ref()
            .is_some_and(|(p, u)| *p == self.provider && u == normalized(self.base_url()))
    }

    /// The consent the user is asked for, with the provider and the address.
    pub fn consent_text_ru(&self) -> String {
        format!(
            "Отправлять текст Rewrite выбранному провайдеру: {} ({})",
            self.provider.name(),
            self.base_url()
        )
    }

    pub fn consent_text_en(&self) -> String {
        format!(
            "Send Rewrite text to the chosen provider: {} ({})",
            self.provider.name(),
            self.base_url()
        )
    }
}

fn normalized(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

/// Why a Rewrite goes to the local model and not to the cloud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotCloud {
    Off,
    NoModel,
    NoKeyFile,
    NoConsent,
    /// The address does not pass the checks.
    Address(CloudError),
}

impl NotCloud {
    pub fn message_ru(&self) -> String {
        match self {
            NotCloud::Off => "Облачный Rewrite выключен.".into(),
            NotCloud::NoModel => "Выберите модель или укажите её ID в настройках.".into(),
            NotCloud::NoKeyFile => {
                "Укажите файл с API-ключом выбранного провайдера в настройках.".into()
            }
            NotCloud::NoConsent => {
                "Нет согласия отправлять текст Rewrite этому провайдеру по этому адресу.".into()
            }
            NotCloud::Address(e) => e.message_ru(),
        }
    }

    pub fn message_en(&self) -> String {
        match self {
            NotCloud::Off => "Cloud Rewrite is off.".into(),
            NotCloud::NoModel => "Choose a model or enter its ID in the settings.".into(),
            NotCloud::NoKeyFile => {
                "Choose the file with the chosen provider's API key in the settings.".into()
            }
            NotCloud::NoConsent => {
                "No consent to send Rewrite text to this provider at this address.".into()
            }
            NotCloud::Address(e) => e.message_en(),
        }
    }
}

/// Whether this Rewrite goes to the cloud: on, a model, a key file, consent for the current provider and address, and
/// an address that passes the checks. No network, no file read.
pub fn admit(s: &CloudSettings) -> Result<(), NotCloud> {
    if !s.enabled {
        return Err(NotCloud::Off);
    }
    check_base_url(s.base_url()).map_err(NotCloud::Address)?;
    if s.model.trim().is_empty() {
        return Err(NotCloud::NoModel);
    }
    if s.key_file.is_none() {
        return Err(NotCloud::NoKeyFile);
    }
    if !s.has_consent() {
        return Err(NotCloud::NoConsent);
    }
    Ok(())
}

/// What went wrong; the texts are those of the previous code. None of them holds the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudError {
    NotAllowed(Box<NotCloud>),
    BadAddress,
    NeedsHttps,
    NoKey,
    /// The key file cannot be read (or is too big to be a key).
    KeyFile,
    BadKeyCharacters,
    NoModel,
    EmptyRequest,
    BadLimit,
    Timeout,
    Connect,
    Status(u16),
    TooLarge,
    BadJson,
    BadModelList,
    /// The stream ended without its final event, or the final event says the answer is not finished.
    Incomplete(Provider),
    Refused,
    Empty,
    TooLong,
    Thinking,
    /// The server sent an error event in the stream.
    StreamError,
    /// The part callback stopped the request (the Rewrite window was closed).
    Cancelled,
}

impl CloudError {
    pub fn message_ru(&self) -> String {
        let s = match self {
            CloudError::NotAllowed(n) => return n.message_ru(),
            CloudError::BadAddress => {
                "Укажите корректный базовый URL без пароля, query-параметров или фрагмента."
            }
            CloudError::NeedsHttps => {
                "Для удалённого сервера требуется HTTPS. HTTP разрешён только для локального loopback-сервера."
            }
            CloudError::NoKey => "Добавьте API-ключ выбранного провайдера в настройках.",
            CloudError::KeyFile => "Не удалось прочитать файл с API-ключом.",
            CloudError::BadKeyCharacters => "Ключ или ID workspace содержит недопустимые символы.",
            CloudError::NoModel => "Выберите модель или укажите её ID в настройках.",
            CloudError::EmptyRequest => "Запрос не содержит текста.",
            CloudError::BadLimit => "Некорректный лимит ответа.",
            CloudError::Timeout => {
                "Сервер не ответил за 90 секунд. Проверьте подключение или выберите более быструю модель."
            }
            CloudError::Connect => "Не удалось подключиться к модели. Проверьте URL и сеть.",
            CloudError::Status(code) => return status_ru(*code),
            CloudError::TooLarge => "Ответ сервера слишком большой.",
            CloudError::BadJson => "Сервер вернул некорректный JSON вместо ответа модели.",
            CloudError::BadModelList => {
                "Сервер вернул неверный список моделей. Укажите ID вручную."
            }
            CloudError::Incomplete(Provider::OpenAi) => {
                "Модель не завершила ответ. Текст не будет применён."
            }
            CloudError::Incomplete(Provider::Anthropic) => {
                "Claude не завершил ответ или достиг лимита. Текст не будет применён."
            }
            CloudError::Incomplete(Provider::DeepSeek) => {
                "Ответ модели обрезан или не завершён. Текст не будет применён."
            }
            CloudError::Refused => "Модель отказалась обрабатывать этот текст.",
            CloudError::Empty => "Модель вернула пустой ответ.",
            CloudError::TooLong => "Текст ответа слишком большой.",
            CloudError::Thinking => {
                "Модель вернула рассуждения вместо готового текста. Выберите instruct-модель с отключённым thinking."
            }
            CloudError::StreamError => "Сервер модели прервал ответ с ошибкой. Попробуйте позже.",
            CloudError::Cancelled => "Rewrite отменён.",
        };
        s.to_string()
    }

    pub fn message_en(&self) -> String {
        let s = match self {
            CloudError::NotAllowed(n) => return n.message_en(),
            CloudError::BadAddress => {
                "Enter a valid base URL without a password, query parameters or a fragment."
            }
            CloudError::NeedsHttps => {
                "A remote server requires HTTPS. HTTP is allowed only for a local loopback server."
            }
            CloudError::NoKey => "Add the chosen provider's API key in the settings.",
            CloudError::KeyFile => "Could not read the API key file.",
            CloudError::BadKeyCharacters => {
                "The key or the workspace ID contains invalid characters."
            }
            CloudError::NoModel => "Choose a model or enter its ID in the settings.",
            CloudError::EmptyRequest => "The request contains no text.",
            CloudError::BadLimit => "Invalid answer limit.",
            CloudError::Timeout => {
                "The server did not answer within 90 seconds. Check the connection or choose a faster model."
            }
            CloudError::Connect => "Could not connect to the model. Check the URL and the network.",
            CloudError::Status(code) => return status_en(*code),
            CloudError::TooLarge => "The server's answer is too large.",
            CloudError::BadJson => {
                "The server returned invalid JSON instead of the model's answer."
            }
            CloudError::BadModelList => {
                "The server returned an invalid model list. Enter the ID by hand."
            }
            CloudError::Incomplete(Provider::OpenAi) => {
                "The model did not finish the answer. The text will not be applied."
            }
            CloudError::Incomplete(Provider::Anthropic) => {
                "Claude did not finish the answer or hit the limit. The text will not be applied."
            }
            CloudError::Incomplete(Provider::DeepSeek) => {
                "The model's answer is cut off or unfinished. The text will not be applied."
            }
            CloudError::Refused => "The model refused to process this text.",
            CloudError::Empty => "The model returned an empty answer.",
            CloudError::TooLong => "The answer text is too large.",
            CloudError::Thinking => {
                "The model returned reasoning instead of the finished text. Choose an instruct model with thinking off."
            }
            CloudError::StreamError => {
                "The model server broke off the answer with an error. Try again later."
            }
            CloudError::Cancelled => "Rewrite cancelled.",
        };
        s.to_string()
    }
}

impl fmt::Display for CloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message_en())
    }
}

impl std::error::Error for CloudError {}

fn status_ru(code: u16) -> String {
    match code {
        401 => "API-ключ не принят сервером (401). Проверьте ключ и выбранного провайдера.".into(),
        403 => "Нет доступа к модели или workspace (403).".into(),
        402 => "Недостаточно средств на счёте API (402).".into(),
        404 => "Модель или API-адрес не найдены (404).".into(),
        429 => "Достигнут лимит API (429). Попробуйте позже.".into(),
        400 | 422 => {
            "Сервер отклонил параметры запроса. Проверьте ID модели и совместимость API.".into()
        }
        300..=399 => {
            "Сервер перенаправляет запрос. Укажите конечный HTTPS URL в настройках.".into()
        }
        500.. => "Сервер модели временно недоступен. Попробуйте позже.".into(),
        _ => format!("Сервер модели вернул ошибку HTTP {code}."),
    }
}

fn status_en(code: u16) -> String {
    match code {
        401 => {
            "The server did not accept the API key (401). Check the key and the chosen provider."
                .into()
        }
        403 => "No access to the model or the workspace (403).".into(),
        402 => "Not enough funds on the API account (402).".into(),
        404 => "Model or API address not found (404).".into(),
        429 => "API limit reached (429). Try again later.".into(),
        400 | 422 => {
            "The server rejected the request parameters. Check the model ID and API compatibility."
                .into()
        }
        300..=399 => {
            "The server redirects the request. Enter the final HTTPS URL in the settings.".into()
        }
        500.. => "The model server is temporarily unavailable. Try again later.".into(),
        _ => format!("The model server returned HTTP error {code}."),
    }
}

/// The address checks; `Ok(true)` = the host is a loopback address.
pub fn check_base_url(url: &str) -> Result<bool, CloudError> {
    let url = url.trim();
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(CloudError::BadAddress);
    };
    if url.contains(['?', '#']) || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(CloudError::BadAddress);
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || ureq::http::Uri::try_from(url).is_err() {
        return Err(CloudError::BadAddress);
    }
    let host = if let Some(h) = authority.strip_prefix('[') {
        h.split(']').next().unwrap_or_default()
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, _)| h)
    };
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if !https && !loopback {
        return Err(CloudError::NeedsHttps);
    }
    Ok(loopback)
}

/// A key read from the user's file; printed as `***`.
struct ApiKey(String);

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Reads the key: spaces and line ends around it are dropped; an empty file is no key, a control character inside it
/// is an error.
/// Shortest key whose end is shown: a shorter one would give away too much of itself.
pub const KEY_TAIL_MIN_LEN: usize = 12;
/// Characters of the key's end the settings window shows.
pub const KEY_TAIL_CHARS: usize = 4;

/// The end of the key in the user's file, for the settings window to show which key is chosen (the key
/// itself is never shown): the last [`KEY_TAIL_CHARS`] characters, or nothing for a key shorter than
/// [`KEY_TAIL_MIN_LEN`]. The same checks as before a request.
pub fn key_tail(path: &Path) -> Result<String, CloudError> {
    let key = read_key(path)?;
    let chars: Vec<char> = key.0.chars().collect();
    if chars.len() < KEY_TAIL_MIN_LEN {
        return Ok(String::new());
    }
    Ok(chars[chars.len() - KEY_TAIL_CHARS..].iter().collect())
}

fn read_key(path: &Path) -> Result<ApiKey, CloudError> {
    let file = std::fs::File::open(path).map_err(|_| CloudError::KeyFile)?;
    let mut text = String::new();
    file.take(MAX_KEY_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| CloudError::KeyFile)?;
    if text.len() as u64 > MAX_KEY_FILE_BYTES {
        return Err(CloudError::KeyFile);
    }
    let key = text.trim();
    if key.is_empty() {
        return Err(CloudError::NoKey);
    }
    if key.chars().any(char::is_control) {
        return Err(CloudError::BadKeyCharacters);
    }
    Ok(ApiKey(key.to_string()))
}

/// What the part callback tells the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    /// The Rewrite window was closed (`Esc`): the request is dropped.
    Stop,
}

/// The HTTP client of cloud Rewrite: ureq with rustls and bundled root certificates, no redirects.
pub struct CloudClient {
    /// Proxy from the environment, as for model downloads.
    agent: ureq::Agent,
    /// No proxy: for loopback addresses.
    direct: ureq::Agent,
}

impl Default for CloudClient {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudClient {
    pub fn new() -> CloudClient {
        let build = |proxy: bool| {
            let mut b = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(0)
                .timeout_global(Some(TIMEOUT))
                .timeout_connect(Some(CONNECT_TIMEOUT))
                .user_agent(concat!("WritePilot/", env!("CARGO_PKG_VERSION")));
            if !proxy {
                b = b.proxy(None);
            }
            ureq::Agent::from(b.build())
        };
        CloudClient {
            agent: build(true),
            direct: build(false),
        }
    }

    /// Rewrites with the cloud provider: every part of the text goes to `on_part` as it comes; the whole text is
    /// returned only if the answer is finished and passes the checks. Refuses without [`admit`].
    pub fn rewrite(
        &self,
        s: &CloudSettings,
        request: &RewriteRequest,
        on_part: &mut dyn FnMut(&str) -> Flow,
    ) -> Result<String, CloudError> {
        admit(s).map_err(|n| CloudError::NotAllowed(Box::new(n)))?;
        if request.instruction.trim().is_empty() || request.text.trim().is_empty() {
            return Err(CloudError::EmptyRequest);
        }
        if !(1..=MAX_OUTPUT_TOKENS).contains(&request.max_tokens) {
            return Err(CloudError::BadLimit);
        }
        let model = s.model.trim();
        let body = match s.provider {
            Provider::OpenAi => json!({
                "model": model,
                "instructions": request.instruction,
                "input": request.text,
                "max_output_tokens": request.max_tokens,
                "store": false,
                "stream": true,
            }),
            Provider::Anthropic => json!({
                "model": model,
                "max_tokens": request.max_tokens,
                "system": request.instruction,
                "messages": [{"role": "user", "content": request.text}],
                "stream": true,
            }),
            Provider::DeepSeek => json!({
                "model": model,
                "messages": [
                    {"role": "system", "content": request.instruction},
                    {"role": "user", "content": request.text},
                ],
                "max_tokens": request.max_tokens,
                "stream": true,
                "thinking": {"type": "disabled"},
            }),
        };
        let response = self.send(s, s.provider.generation_path(), Some(&body))?;
        let mut stream = Stream::new(s.provider);
        let mut parser = Sse::default();
        read_limited(response, &mut |chunk| {
            for data in parser.push(chunk) {
                stream.event(&data, on_part)?;
            }
            Ok(stream.ended)
        })?;
        stream.finish()
    }

    /// Model ids of the provider (`GET {base}/models`), sorted, without repeats.
    pub fn list_models(&self, s: &CloudSettings) -> Result<Vec<String>, CloudError> {
        let response = self.send(s, "models", None)?;
        let mut body = Vec::new();
        read_limited(response, &mut |chunk| {
            body.extend_from_slice(chunk);
            Ok(false)
        })?;
        let v: Value = serde_json::from_slice(&body).map_err(|_| CloudError::BadJson)?;
        let data = v
            .get("data")
            .and_then(Value::as_array)
            .ok_or(CloudError::BadModelList)?;
        let mut ids: Vec<String> = data
            .iter()
            .filter_map(|m| m.get("id")?.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    /// Checks, key, headers; a status other than 2xx is an error (a redirect is never followed).
    fn send(
        &self,
        s: &CloudSettings,
        path: &str,
        body: Option<&Value>,
    ) -> Result<ureq::http::Response<ureq::Body>, CloudError> {
        let loopback = check_base_url(s.base_url())?;
        if body.is_some() && s.model.trim().is_empty() {
            return Err(CloudError::NoModel);
        }
        let workspace = s.workspace_id.trim();
        if workspace.chars().any(char::is_control) {
            return Err(CloudError::BadKeyCharacters);
        }
        let key = read_key(s.key_file.as_deref().ok_or(CloudError::NoKey)?)?;
        let url = format!("{}/{path}", normalized(s.base_url()));
        let agent = if loopback { &self.direct } else { &self.agent };
        let result = match body {
            Some(b) => {
                let bytes = serde_json::to_vec(b).map_err(|_| CloudError::EmptyRequest)?;
                headers(
                    agent.post(&url),
                    s.provider,
                    &key,
                    workspace,
                    "text/event-stream",
                )
                .content_type("application/json")
                .send(&bytes[..])
            }
            None => headers(
                agent.get(&url),
                s.provider,
                &key,
                workspace,
                "application/json",
            )
            .call(),
        };
        let response = result.map_err(|e| match e {
            ureq::Error::Timeout(_) => CloudError::Timeout,
            _ => CloudError::Connect,
        })?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(CloudError::Status(status));
        }
        let length = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        if length.is_some_and(|n| n > MAX_RESPONSE_BYTES as u64) {
            return Err(CloudError::TooLarge);
        }
        Ok(response)
    }
}

/// The key and version headers of the provider.
fn headers<B>(
    b: ureq::RequestBuilder<B>,
    provider: Provider,
    key: &ApiKey,
    workspace: &str,
    accept: &str,
) -> ureq::RequestBuilder<B> {
    let b = b.header("Accept", accept);
    match provider {
        Provider::Anthropic => {
            let b = b
                .header("x-api-key", key.0.as_str())
                .header("anthropic-version", ANTHROPIC_VERSION);
            if workspace.is_empty() {
                b
            } else {
                b.header("anthropic-workspace-id", workspace)
            }
        }
        Provider::OpenAi | Provider::DeepSeek => {
            b.header("Authorization", format!("Bearer {}", key.0))
        }
    }
}

/// Reads the body in chunks up to [`MAX_RESPONSE_BYTES`]; `chunk` returns `true` to stop reading (the stream ended).
fn read_limited(
    response: ureq::http::Response<ureq::Body>,
    chunk: &mut dyn FnMut(&[u8]) -> Result<bool, CloudError>,
) -> Result<(), CloudError> {
    let mut reader = response.into_body().into_reader();
    let mut buf = [0u8; 8192];
    let mut total = 0usize;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) if is_timeout(&e) => return Err(CloudError::Timeout),
            // a broken connection: what came so far is judged as an unfinished answer
            Err(_) => 0,
        };
        if n == 0 {
            return Ok(());
        }
        total += n;
        if total > MAX_RESPONSE_BYTES {
            return Err(CloudError::TooLarge);
        }
        if chunk(&buf[..n])? {
            return Ok(());
        }
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::TimedOut
        || e.get_ref()
            .and_then(|x| x.downcast_ref::<ureq::Error>())
            .is_some_and(|x| matches!(x, ureq::Error::Timeout(_)))
}

/// Server-sent events: the `data` of each event (several `data` lines joined by a line end); comments and other
/// fields are skipped.
#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Option<String>,
}

impl Sse {
    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in bytes {
            if b != b'\n' {
                self.line.push(b);
                continue;
            }
            let raw = std::mem::take(&mut self.line);
            let line = String::from_utf8_lossy(raw.strip_suffix(b"\r").unwrap_or(&raw));
            if line.is_empty() {
                out.extend(self.data.take());
            } else if let Some(v) = line.strip_prefix("data:") {
                let v = v.strip_prefix(' ').unwrap_or(v);
                match self.data.as_mut() {
                    Some(d) => {
                        d.push('\n');
                        d.push_str(v);
                    }
                    None => self.data = Some(v.to_string()),
                }
            }
        }
        out
    }
}

/// The text and the end state of one streamed answer.
struct Stream {
    provider: Provider,
    text: String,
    chars: usize,
    /// The final event came and says the answer is finished.
    finished: bool,
    /// Nothing more is expected.
    ended: bool,
    refused: bool,
}

impl Stream {
    fn new(provider: Provider) -> Stream {
        Stream {
            provider,
            text: String::new(),
            chars: 0,
            finished: false,
            ended: false,
            refused: false,
        }
    }

    fn part(
        &mut self,
        part: &str,
        on_part: &mut dyn FnMut(&str) -> Flow,
    ) -> Result<(), CloudError> {
        if part.is_empty() {
            return Ok(());
        }
        self.chars += part.chars().count();
        if self.chars > MAX_TEXT_CHARS {
            return Err(CloudError::TooLong);
        }
        self.text.push_str(part);
        match on_part(part) {
            Flow::Continue => Ok(()),
            Flow::Stop => Err(CloudError::Cancelled),
        }
    }

    fn event(
        &mut self,
        data: &str,
        on_part: &mut dyn FnMut(&str) -> Flow,
    ) -> Result<(), CloudError> {
        if self.ended {
            return Ok(());
        }
        if self.provider == Provider::DeepSeek && data.trim() == "[DONE]" {
            self.ended = true;
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).map_err(|_| CloudError::BadJson)?;
        let str_at = |v: &Value, path: &[&str]| -> Option<String> {
            path.iter()
                .try_fold(v, |v, k| v.get(k))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        match self.provider {
            Provider::OpenAi => match v.get("type").and_then(Value::as_str).unwrap_or_default() {
                "response.output_text.delta" => {
                    self.part(&str_at(&v, &["delta"]).unwrap_or_default(), on_part)?
                }
                "response.refusal.delta" | "response.refusal.done" => {
                    return Err(CloudError::Refused);
                }
                "response.completed" | "response.incomplete" | "response.failed" => {
                    let r = v.get("response");
                    let refusal = r
                        .and_then(|r| r.get("output")?.as_array().cloned())
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|item| item.get("content")?.as_array().cloned())
                        .flatten()
                        .any(|c| c.get("type").and_then(Value::as_str) == Some("refusal"));
                    if refusal {
                        return Err(CloudError::Refused);
                    }
                    self.finished = r.and_then(|r| r.get("status")?.as_str()) == Some("completed");
                    self.ended = true;
                }
                "error" => return Err(CloudError::StreamError),
                _ => {}
            },
            Provider::Anthropic => {
                match v.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "content_block_delta"
                        if str_at(&v, &["delta", "type"]).as_deref() == Some("text_delta") =>
                    {
                        self.part(&str_at(&v, &["delta", "text"]).unwrap_or_default(), on_part)?
                    }
                    "message_delta" => {
                        if let Some(reason) = str_at(&v, &["delta", "stop_reason"]) {
                            self.refused = reason == "refusal";
                            self.finished = matches!(reason.as_str(), "end_turn" | "stop_sequence");
                            self.ended = true;
                        }
                    }
                    "error" => return Err(CloudError::StreamError),
                    _ => {}
                }
            }
            Provider::DeepSeek => {
                if v.get("error").is_some() {
                    return Err(CloudError::StreamError);
                }
                let Some(choice) = v
                    .get("choices")
                    .and_then(Value::as_array)
                    .and_then(|c| c.first())
                else {
                    return Ok(());
                };
                if str_at(choice, &["delta", "refusal"]).is_some_and(|r| !r.trim().is_empty()) {
                    return Err(CloudError::Refused);
                }
                self.part(
                    &str_at(choice, &["delta", "content"]).unwrap_or_default(),
                    on_part,
                )?;
                if let Some(reason) = str_at(choice, &["finish_reason"]) {
                    self.finished = reason == "stop";
                }
            }
        }
        Ok(())
    }

    /// The checks of the whole answer.
    fn finish(self) -> Result<String, CloudError> {
        if self.refused {
            return Err(CloudError::Refused);
        }
        if !self.finished {
            return Err(CloudError::Incomplete(self.provider));
        }
        if self.text.trim().is_empty() {
            return Err(CloudError::Empty);
        }
        let lower = self.text.to_lowercase();
        if lower.contains("<think") || lower.contains("</think") {
            return Err(CloudError::Thinking);
        }
        Ok(self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const KEY: &str = "sk-test-not-a-real-key-123";

    #[test]
    fn settings_go_through_json_with_the_consent_and_without_the_key() {
        let dir = std::env::temp_dir().join(format!("writepilot-cloud-serde-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key_file = dir.join("key.txt");
        std::fs::write(&key_file, format!("  {KEY}\n")).unwrap();
        let mut s = CloudSettings::default();
        s.choose_cloud(Provider::Anthropic, "", "claude-model", key_file.clone());
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains(KEY), "{json}");
        assert!(json.contains(r#""provider":"anthropic""#), "{json}");
        let back: CloudSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
        assert!(back.cloud_chosen());
        // A file written before the field existed: the defaults, local Rewrite.
        let old: CloudSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old, CloudSettings::default());
        assert!(!old.cloud_chosen());
        // The end of the key only; short keys show nothing; the checks of a request apply.
        assert_eq!(key_tail(&key_file).unwrap(), "-123");
        std::fs::write(&key_file, "sk-short").unwrap();
        assert_eq!(key_tail(&key_file).unwrap(), "");
        std::fs::write(&key_file, "   ").unwrap();
        assert_eq!(key_tail(&key_file), Err(CloudError::NoKey));
        std::fs::write(&key_file, "sk-abc\u{7}defghijklmnop").unwrap();
        assert_eq!(key_tail(&key_file), Err(CloudError::BadKeyCharacters));
        assert_eq!(key_tail(&dir.join("missing.txt")), Err(CloudError::KeyFile));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A pretend HTTP server on 127.0.0.1: answers each connection with the next canned response and keeps the raw
    /// requests.
    struct Server {
        base: String,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        fn start(responses: Vec<Vec<u8>>) -> Server {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let base = format!(
                "http://127.0.0.1:{}/v1",
                listener.local_addr().expect("addr").port()
            );
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&requests);
            std::thread::spawn(move || {
                for resp in responses {
                    let Ok((mut conn, _)) = listener.accept() else {
                        return;
                    };
                    let raw = read_request(&mut conn);
                    seen.lock().expect("lock").push(raw);
                    let _ = conn.write_all(&resp);
                    let _ = conn.flush();
                }
            });
            Server { base, requests }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("lock").clone()
        }
    }

    fn read_request(conn: &mut std::net::TcpStream) -> String {
        let mut raw = Vec::new();
        let mut byte = [0u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            if conn.read(&mut byte).unwrap_or(0) == 0 {
                break;
            }
            raw.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&raw).to_string();
        let length = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        let _ = conn.read_exact(&mut body);
        head + &String::from_utf8_lossy(&body)
    }

    fn sse(events: &[&str]) -> Vec<u8> {
        let mut out =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                .to_vec();
        for e in events {
            out.extend_from_slice(e.as_bytes());
            out.extend_from_slice(b"\n\n");
        }
        out
    }

    fn status(code: u16, extra: &str) -> Vec<u8> {
        format!("HTTP/1.1 {code} X\r\nContent-Length: 2\r\nConnection: close\r\n{extra}\r\n{{}}")
            .into_bytes()
    }

    struct Fixture {
        _dir: TempDir,
        settings: CloudSettings,
    }

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("writepilot-cloud-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        TempDir(dir)
    }

    fn fixture(provider: Provider, base: &str, key_file_text: &str) -> Fixture {
        let dir = temp_dir();
        let key_file = dir.0.join("key.txt");
        std::fs::write(&key_file, key_file_text).expect("key file");
        let mut settings = CloudSettings {
            enabled: true,
            model: "test-model".into(),
            key_file: Some(key_file),
            ..CloudSettings::default()
        };
        settings.set_provider(provider);
        settings.set_base_url(base);
        settings.give_consent();
        Fixture {
            _dir: dir,
            settings,
        }
    }

    fn request() -> RewriteRequest {
        RewriteRequest {
            instruction: "Rewrite the text.".into(),
            text: r#"{"source_text":"hi there"}"#.into(),
            max_tokens: 8192,
            local_max_tokens: 84,
        }
    }

    fn run(
        provider: Provider,
        responses: Vec<Vec<u8>>,
    ) -> (Result<String, CloudError>, Vec<String>, Vec<String>) {
        let server = Server::start(responses);
        let f = fixture(provider, &server.base, &format!("{KEY}\n"));
        let mut parts = Vec::new();
        let result = CloudClient::new().rewrite(&f.settings, &request(), &mut |p| {
            parts.push(p.to_string());
            Flow::Continue
        });
        (result, parts, server.requests())
    }

    fn body_of(raw: &str) -> Value {
        serde_json::from_str(raw.split("\r\n\r\n").nth(1).expect("body")).expect("json body")
    }

    fn header<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
        raw.split("\r\n\r\n").next()?.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    const OPENAI_OK: [&str; 4] = [
        r#"event: response.created
data: {"type":"response.created","response":{"status":"in_progress"}}"#,
        r#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"Hello"}"#,
        r#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":", world"}"#,
        r#"event: response.completed
data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"Hello, world"}]}]}}"#,
    ];

    #[test]
    fn choosing_a_cloud_model_permits_at_once_and_a_new_address_goes_back_to_the_local_model() {
        let d = CloudSettings::default();
        assert!(!d.cloud_chosen(), "the local model by default");
        assert_eq!(admit(&d), Err(NotCloud::Off));
        let mut s = CloudSettings::default();
        s.choose_cloud(Provider::Anthropic, "", " claude-model ", PathBuf::from("/keys/anthropic"));
        assert!(s.cloud_chosen());
        assert_eq!(admit(&s), Ok(()), "no separate consent step");
        assert_eq!(s.model, "claude-model");
        assert_eq!(s.base_url(), "https://api.anthropic.com/v1");
        let mut moved = s.clone();
        moved.set_base_url("https://proxy.example.com/v1");
        assert!(!moved.cloud_chosen(), "a new address brings Rewrite back to the local model");
        assert_eq!(admit(&moved), Err(NotCloud::NoConsent));
        let mut other = s.clone();
        other.set_provider(Provider::OpenAi);
        assert!(!other.cloud_chosen());
        s.choose_local();
        assert!(!s.cloud_chosen());
        s.enabled = true;
        assert_eq!(admit(&s), Err(NotCloud::NoConsent), "turning the flag back on is not a choice of the cloud");
    }

    #[test]
    fn openai_request_and_stream() {
        let (result, parts, reqs) = run(Provider::OpenAi, vec![sse(&OPENAI_OK)]);
        assert_eq!(result, Ok("Hello, world".to_string()));
        assert_eq!(parts, vec!["Hello", ", world"]);
        assert_eq!(reqs.len(), 1);
        let raw = &reqs[0];
        assert!(raw.starts_with("POST /v1/responses HTTP/1.1\r\n"), "{raw}");
        assert_eq!(
            header(raw, "authorization"),
            Some(format!("Bearer {KEY}").as_str())
        );
        assert_eq!(header(raw, "accept"), Some("text/event-stream"));
        assert_eq!(header(raw, "x-api-key"), None);
        assert_eq!(
            body_of(raw),
            json!({"model":"test-model","instructions":"Rewrite the text.","input":"{\"source_text\":\"hi there\"}","max_output_tokens":8192,"store":false,"stream":true})
        );
    }

    #[test]
    fn anthropic_request_and_stream() {
        let events = [
            r#"event: message_start
data: {"type":"message_start","message":{"id":"m","content":[],"stop_reason":null}}"#,
            r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            ": a comment line",
            r#"event: ping
data: {"type": "ping"}"#,
            r#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Привет"}}"#,
            r#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":", мир"}}"#,
            r#"event: content_block_stop
data: {"type":"content_block_stop","index":0}"#,
            r#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":5}}"#,
            r#"event: message_stop
data: {"type":"message_stop"}"#,
        ];
        let server = Server::start(vec![sse(&events)]);
        let mut f = fixture(Provider::Anthropic, &server.base, &format!("  {KEY}\r\n"));
        f.settings.workspace_id = "wrkspc_test".into();
        let mut parts = Vec::new();
        let result = CloudClient::new().rewrite(&f.settings, &request(), &mut |p| {
            parts.push(p.to_string());
            Flow::Continue
        });
        assert_eq!(result, Ok("Привет, мир".to_string()));
        assert_eq!(parts, vec!["Привет", ", мир"]);
        let raw = &server.requests()[0];
        assert!(raw.starts_with("POST /v1/messages HTTP/1.1\r\n"), "{raw}");
        assert_eq!(header(raw, "x-api-key"), Some(KEY));
        assert_eq!(header(raw, "anthropic-version"), Some("2026-10-21"));
        assert_eq!(header(raw, "anthropic-workspace-id"), Some("wrkspc_test"));
        assert_eq!(header(raw, "authorization"), None);
        assert_eq!(
            body_of(raw),
            json!({"model":"test-model","max_tokens":8192,"system":"Rewrite the text.","messages":[{"role":"user","content":"{\"source_text\":\"hi there\"}"}],"stream":true})
        );
        // without a workspace id the header is not sent
        let (_, _, reqs) = run(Provider::Anthropic, vec![sse(&events)]);
        assert_eq!(header(&reqs[0], "anthropic-workspace-id"), None);
    }

    fn deepseek(parts: &[&str], finish: &str) -> Vec<u8> {
        let mut events: Vec<String> = vec![
            r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}"#.into(),
        ];
        events.extend(parts.iter().map(|p| format!(r#"data: {{"choices":[{{"index":0,"delta":{{"content":{}}},"finish_reason":null}}]}}"#, json!(p))));
        events.push(format!(r#"data: {{"choices":[{{"index":0,"delta":{{"content":null}},"finish_reason":"{finish}"}}]}}"#));
        events.push("data: [DONE]".into());
        sse(&events.iter().map(String::as_str).collect::<Vec<_>>())
    }

    #[test]
    fn deepseek_request_and_stream() {
        let (result, parts, reqs) = run(
            Provider::DeepSeek,
            vec![deepseek(&["Good", " day"], "stop")],
        );
        assert_eq!(result, Ok("Good day".to_string()));
        assert_eq!(parts, vec!["Good", " day"]);
        let raw = &reqs[0];
        assert!(
            raw.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
            "{raw}"
        );
        assert_eq!(
            header(raw, "authorization"),
            Some(format!("Bearer {KEY}").as_str())
        );
        assert_eq!(
            body_of(raw),
            json!({"model":"test-model","messages":[{"role":"system","content":"Rewrite the text."},{"role":"user","content":"{\"source_text\":\"hi there\"}"}],"max_tokens":8192,"stream":true,"thinking":{"type":"disabled"}})
        );
    }

    #[test]
    fn unfinished_answers_are_errors() {
        // the stream breaks off before the final event
        let (r, parts, _) = run(Provider::OpenAi, vec![sse(&OPENAI_OK[..3])]);
        assert_eq!(r, Err(CloudError::Incomplete(Provider::OpenAi)));
        assert_eq!(
            parts,
            vec!["Hello", ", world"],
            "the window saw the parts, the text is not applied"
        );
        let incomplete = r#"data: {"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}}"#;
        let (r, _, _) = run(Provider::OpenAi, vec![sse(&[OPENAI_OK[1], incomplete])]);
        assert_eq!(r, Err(CloudError::Incomplete(Provider::OpenAi)));
        let max = r#"data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#;
        let text = r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#;
        let (r, _, _) = run(Provider::Anthropic, vec![sse(&[text, max])]);
        assert_eq!(r, Err(CloudError::Incomplete(Provider::Anthropic)));
        let (r, _, _) = run(Provider::Anthropic, vec![sse(&[text])]);
        assert_eq!(r, Err(CloudError::Incomplete(Provider::Anthropic)));
        let (r, _, _) = run(Provider::DeepSeek, vec![deepseek(&["Good"], "length")]);
        assert_eq!(r, Err(CloudError::Incomplete(Provider::DeepSeek)));
        assert_eq!(
            r.unwrap_err().message_ru(),
            "Ответ модели обрезан или не завершён. Текст не будет применён."
        );
        let cut =
            r#"data: {"choices":[{"index":0,"delta":{"content":"Good"},"finish_reason":null}]}"#;
        let (r, _, _) = run(Provider::DeepSeek, vec![sse(&[cut])]);
        assert_eq!(r, Err(CloudError::Incomplete(Provider::DeepSeek)));
    }

    #[test]
    fn refusals_thinking_and_empty_answers_are_errors() {
        let refusal = r#"data: {"type":"response.refusal.delta","delta":"I can't help with that"}"#;
        assert_eq!(
            run(Provider::OpenAi, vec![sse(&[refusal])]).0,
            Err(CloudError::Refused)
        );
        let refusal_done = r#"data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"refusal","refusal":"no"}]}]}}"#;
        assert_eq!(
            run(Provider::OpenAi, vec![sse(&[OPENAI_OK[1], refusal_done])]).0,
            Err(CloudError::Refused)
        );
        let refused = r#"data: {"type":"message_delta","delta":{"stop_reason":"refusal"}}"#;
        assert_eq!(
            run(Provider::Anthropic, vec![sse(&[refused])]).0,
            Err(CloudError::Refused)
        );
        let ds =
            r#"data: {"choices":[{"index":0,"delta":{"refusal":"No."},"finish_reason":null}]}"#;
        assert_eq!(
            run(Provider::DeepSeek, vec![sse(&[ds, "data: [DONE]"])]).0,
            Err(CloudError::Refused)
        );
        let (r, _, _) = run(
            Provider::DeepSeek,
            vec![deepseek(&["<THINK>hmm</think>", "Good"], "stop")],
        );
        assert_eq!(r, Err(CloudError::Thinking));
        let (r, _, _) = run(Provider::DeepSeek, vec![deepseek(&["  "], "stop")]);
        assert_eq!(r, Err(CloudError::Empty));
        let error =
            r#"data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
        assert_eq!(
            run(Provider::Anthropic, vec![sse(&[error])]).0,
            Err(CloudError::StreamError)
        );
        let long = "x".repeat(60_000);
        let (r, _, _) = run(Provider::DeepSeek, vec![deepseek(&[&long, &long], "stop")]);
        assert_eq!(r, Err(CloudError::TooLong));
    }

    #[test]
    fn http_errors_have_their_texts_and_redirects_are_not_followed() {
        let cases = [
            (
                401,
                "API-ключ не принят сервером (401). Проверьте ключ и выбранного провайдера.",
            ),
            (402, "Недостаточно средств на счёте API (402)."),
            (403, "Нет доступа к модели или workspace (403)."),
            (404, "Модель или API-адрес не найдены (404)."),
            (429, "Достигнут лимит API (429). Попробуйте позже."),
            (
                422,
                "Сервер отклонил параметры запроса. Проверьте ID модели и совместимость API.",
            ),
            (500, "Сервер модели временно недоступен. Попробуйте позже."),
            (
                302,
                "Сервер перенаправляет запрос. Укажите конечный HTTPS URL в настройках.",
            ),
            (418, "Сервер модели вернул ошибку HTTP 418."),
        ];
        for (code, text) in cases {
            let (r, _, _) = run(Provider::OpenAi, vec![status(code, "")]);
            let e = r.expect_err("an error");
            assert_eq!(e, CloudError::Status(code));
            assert_eq!(e.message_ru(), text);
            assert!(!e.message_en().is_empty());
        }
        assert_eq!(
            CloudError::Status(401).message_en(),
            "The server did not accept the API key (401). Check the key and the chosen provider."
        );
        // the redirect target would be this same server: a second request would show it was followed
        let server = Server::start(vec![
            status(302, "Location: /v1/elsewhere\r\n"),
            sse(&OPENAI_OK),
        ]);
        let f = fixture(Provider::OpenAi, &server.base, KEY);
        let r = CloudClient::new().rewrite(&f.settings, &request(), &mut |_| Flow::Continue);
        assert_eq!(r, Err(CloudError::Status(302)));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(server.requests().len(), 1, "the redirect is not followed");
    }

    #[test]
    fn answers_over_two_megabytes_are_errors() {
        // comment lines: the text limit must not stop the stream before the byte limit
        let big = format!(": {}", "a".repeat(10_000));
        let events: Vec<&str> = std::iter::repeat_n(big.as_str(), 220).collect();
        let (r, _, _) = run(Provider::OpenAi, vec![sse(&events)]);
        assert_eq!(r, Err(CloudError::TooLarge));
        let declared = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_RESPONSE_BYTES + 1
        )
        .into_bytes();
        let (r, parts, _) = run(Provider::OpenAi, vec![declared]);
        assert_eq!(r, Err(CloudError::TooLarge));
        assert!(parts.is_empty());
    }

    #[test]
    fn the_callback_can_stop_the_request() {
        let server = Server::start(vec![sse(&OPENAI_OK)]);
        let f = fixture(Provider::OpenAi, &server.base, KEY);
        let mut parts = Vec::new();
        let r = CloudClient::new().rewrite(&f.settings, &request(), &mut |p| {
            parts.push(p.to_string());
            Flow::Stop
        });
        assert_eq!(r, Err(CloudError::Cancelled));
        assert_eq!(parts, vec!["Hello"], "nothing after the stop");
    }

    #[test]
    fn address_checks_refuse_without_the_network() {
        assert_eq!(check_base_url("https://api.openai.com/v1"), Ok(false));
        assert_eq!(check_base_url("http://127.0.0.1:8080/v1"), Ok(true));
        assert_eq!(check_base_url("http://localhost:8080"), Ok(true));
        assert_eq!(check_base_url("http://[::1]:8080/v1"), Ok(true));
        assert_eq!(
            check_base_url("http://api.openai.com/v1"),
            Err(CloudError::NeedsHttps)
        );
        assert_eq!(
            check_base_url("http://10.0.0.5/v1"),
            Err(CloudError::NeedsHttps)
        );
        assert_eq!(
            check_base_url("https://user:pass@api.openai.com/v1"),
            Err(CloudError::BadAddress)
        );
        assert_eq!(
            check_base_url("https://api.openai.com/v1?x=1"),
            Err(CloudError::BadAddress)
        );
        assert_eq!(
            check_base_url("https://api.openai.com/v1#top"),
            Err(CloudError::BadAddress)
        );
        assert_eq!(
            check_base_url("ftp://api.openai.com"),
            Err(CloudError::BadAddress)
        );
        assert_eq!(check_base_url("https://"), Err(CloudError::BadAddress));
        // a refused address never reaches a server: nothing listens on these
        let f = fixture(Provider::OpenAi, "http://192.0.2.1/v1", KEY);
        let r = CloudClient::new().rewrite(&f.settings, &request(), &mut |_| Flow::Continue);
        assert_eq!(
            r,
            Err(CloudError::NotAllowed(Box::new(NotCloud::Address(
                CloudError::NeedsHttps
            ))))
        );
        let f = fixture(Provider::OpenAi, "https://user:secret@192.0.2.1/v1", KEY);
        assert_eq!(
            CloudClient::new().list_models(&f.settings),
            Err(CloudError::BadAddress)
        );
    }

    #[test]
    fn admission_needs_on_model_key_file_and_consent_for_this_address() {
        let f = fixture(Provider::OpenAi, "", KEY);
        assert_eq!(admit(&f.settings), Ok(()));
        assert_eq!(f.settings.base_url(), "https://api.openai.com/v1");
        assert_eq!(
            admit(&CloudSettings::default()),
            Err(NotCloud::Off),
            "off by default"
        );
        let mut s = f.settings.clone();
        s.enabled = false;
        assert_eq!(admit(&s), Err(NotCloud::Off));
        let mut s = f.settings.clone();
        s.model = " ".into();
        assert_eq!(admit(&s), Err(NotCloud::NoModel));
        let mut s = f.settings.clone();
        s.key_file = None;
        assert_eq!(admit(&s), Err(NotCloud::NoKeyFile));
        let mut s = f.settings.clone();
        s.withdraw_consent();
        assert_eq!(admit(&s), Err(NotCloud::NoConsent));
        let r = CloudClient::new().rewrite(&s, &request(), &mut |_| Flow::Continue);
        assert_eq!(
            r,
            Err(CloudError::NotAllowed(Box::new(NotCloud::NoConsent)))
        );
        // a new address withdraws the consent, also when the old one is typed again
        let mut s = f.settings.clone();
        s.set_base_url("https://proxy.example.com/v1");
        assert_eq!(admit(&s), Err(NotCloud::NoConsent));
        s.set_base_url("https://api.openai.com/v1");
        assert_eq!(admit(&s), Err(NotCloud::NoConsent));
        // the same address with a trailing slash is the same address
        let mut s = f.settings.clone();
        s.set_base_url("https://api.openai.com/v1/");
        assert_eq!(admit(&s), Ok(()));
        // another provider: its default address and no consent
        let mut s = f.settings.clone();
        s.set_provider(Provider::Anthropic);
        assert_eq!(s.base_url(), "https://api.anthropic.com/v1");
        assert_eq!(admit(&s), Err(NotCloud::NoConsent));
        assert_eq!(
            s.consent_text_ru(),
            "Отправлять текст Rewrite выбранному провайдеру: Anthropic (https://api.anthropic.com/v1)"
        );
        assert_eq!(
            NotCloud::NoConsent.message_en(),
            "No consent to send Rewrite text to this provider at this address."
        );
    }

    #[test]
    fn key_is_trimmed_checked_and_never_printed() {
        let dir = temp_dir();
        let path = dir.0.join("k");
        std::fs::write(&path, format!("{KEY}\r\n")).expect("write");
        let key = read_key(&path).expect("key");
        assert_eq!(key.0, KEY);
        assert_eq!(format!("{key:?}"), "***");
        std::fs::write(&path, "sk-abc\u{1}def").expect("write");
        let e = read_key(&path).expect_err("control character");
        assert_eq!(e, CloudError::BadKeyCharacters);
        assert!(!format!("{e:?} {e}").contains("sk-abc"));
        std::fs::write(&path, " \n").expect("write");
        assert_eq!(read_key(&path).expect_err("empty"), CloudError::NoKey);
        assert_eq!(
            read_key(&dir.0.join("missing")).expect_err("missing"),
            CloudError::KeyFile
        );
        std::fs::write(&path, "k".repeat(70_000)).expect("write");
        assert_eq!(read_key(&path).expect_err("too big"), CloudError::KeyFile);
        // neither the settings nor an error of a request show the key
        let server = Server::start(vec![status(401, "")]);
        let f = fixture(Provider::OpenAi, &server.base, KEY);
        let e = CloudClient::new()
            .rewrite(&f.settings, &request(), &mut |_| Flow::Continue)
            .expect_err("401");
        for printed in [
            format!("{:?}", f.settings),
            format!("{e:?}"),
            e.to_string(),
            e.message_ru(),
        ] {
            assert!(!printed.contains(KEY), "{printed}");
        }
        // a control character in the workspace id is refused before the network
        let mut s = fixture(Provider::Anthropic, "http://127.0.0.1:9/v1", KEY).settings;
        s.workspace_id = "w\n1".into();
        assert_eq!(
            CloudClient::new().list_models(&s),
            Err(CloudError::BadKeyCharacters)
        );
    }

    #[test]
    fn model_list_is_sorted_and_unique() {
        let body = r#"{"object":"list","data":[{"id":"gpt-b"},{"id":"gpt-a"},{"id":"gpt-b"},{"id":" "},{"object":"model"}]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = Server::start(vec![resp.into_bytes(), status(200, "")]);
        let f = fixture(Provider::Anthropic, &server.base, KEY);
        assert_eq!(
            CloudClient::new().list_models(&f.settings),
            Ok(vec!["gpt-a".to_string(), "gpt-b".to_string()])
        );
        assert_eq!(
            CloudClient::new().list_models(&f.settings),
            Err(CloudError::BadModelList),
            "{{}} has no data"
        );
        let raw = &server.requests()[0];
        assert!(raw.starts_with("GET /v1/models HTTP/1.1\r\n"), "{raw}");
        assert_eq!(header(raw, "x-api-key"), Some(KEY));
        assert_eq!(header(raw, "accept"), Some("application/json"));
    }

    #[test]
    fn request_limits() {
        let f = fixture(Provider::OpenAi, "http://127.0.0.1:9/v1", KEY);
        let c = CloudClient::new();
        let empty = RewriteRequest {
            text: " ".into(),
            ..request()
        };
        assert_eq!(
            c.rewrite(&f.settings, &empty, &mut |_| Flow::Continue),
            Err(CloudError::EmptyRequest)
        );
        let huge = RewriteRequest {
            max_tokens: MAX_OUTPUT_TOKENS + 1,
            ..request()
        };
        assert_eq!(
            c.rewrite(&f.settings, &huge, &mut |_| Flow::Continue),
            Err(CloudError::BadLimit)
        );
    }

    #[test]
    fn sse_parser_joins_data_lines_and_splits_on_blank_lines() {
        let mut p = Sse::default();
        assert_eq!(p.push(b"event: x\r\ndata: a\r\nda"), Vec::<String>::new());
        assert_eq!(
            p.push(b"ta: b\r\n\r\n: comment\n\ndata:c\n\n"),
            vec!["a\nb".to_string(), "c".to_string()]
        );
    }
}
