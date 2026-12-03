use crate::{
    Proxy,
    extra::{Invite, Role},
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, header::HeaderValue, redirect::Policy};
use serde_json::{Value, json};
use std::{env, time::Duration};

pub struct Api {
    client: Client,
    url: String,
    auth: HeaderValue,
    pub org: Value,
}
impl Api {
    pub async fn verified(proxy: &Proxy, alias: &str) -> Result<Self> {
        let hosted = proxy.identity(alias).await?;
        let env_name = format!(
            "LINLET_API_KEY_{}",
            alias.replace('-', "_").to_ascii_uppercase()
        );
        let key = env::var(&env_name)
            .with_context(|| format!("Configure {env_name} for the Linear GraphQL API"))?;
        let mut auth = HeaderValue::from_str(&key).context("Invalid credential format")?;
        auth.set_sensitive(true);
        let mut api = Self {
            client: Client::builder()
                .redirect(Policy::none())
                .timeout(Duration::from_secs(45))
                .build()?,
            url: "https://api.linear.app/graphql".into(),
            auth,
            org: Value::Null,
        };
        #[cfg(test)]
        if let Some(url) = &proxy.test_api {
            api.url = url.clone();
        }
        api.org = api
            .query("query{organization{id name urlKey}}", json!({}))
            .await?["organization"]
            .clone();
        api.check_id(
            hosted["id"]
                .as_str()
                .context("Missing hosted workspace ID")?,
        )?;
        Ok(api)
    }
    pub fn check_id(&self, id: &str) -> Result<()> {
        ensure!(
            !id.is_empty() && self.org["id"].as_str() == Some(id),
            "Workspace UUID mismatch"
        );
        Ok(())
    }
    pub async fn query(&self, doc: &str, variables: Value) -> Result<Value> {
        let r = self
            .client
            .post(&self.url)
            .header("Authorization", self.auth.clone())
            .json(&json!({"query":doc,"variables":variables}))
            .send()
            .await?;
        ensure!(
            r.status().is_success(),
            "Linear GraphQL returned HTTP {}",
            r.status()
        );
        let v: Value = r.json().await?;
        if let Some(err) = v["errors"].as_array().and_then(|e| e.first()) {
            // Never echo variables, which can contain email confirmation codes.
            bail!(
                "Linear rejected operation ({})",
                err.pointer("/extensions/code")
                    .and_then(Value::as_str)
                    .unwrap_or("GraphQL error")
            );
        }
        v.get("data").cloned().context("Missing GraphQL data")
    }
    pub async fn mutate(&self, doc: &str, vars: Value) -> Result<Value> {
        let v = self.query(doc, vars).await?["result"].clone();
        ensure!(v["success"] == true, "Linear did not confirm mutation");
        Ok(v)
    }
    pub async fn update(&self, input: Value) -> Result<Value> {
        self.mutate("mutation($input:OrganizationUpdateInput!){result:organizationUpdate(input:$input){success organization{id name urlKey logoUrl fiscalYearStartMonth}}}",json!({"input":input})).await
    }
    pub async fn invite(&self, a: Invite) -> Result<Value> {
        let org = self
            .query(
                "query{organization{id subscription{id} trialEndsAt}}",
                json!({}),
            )
            .await?["organization"]
            .clone();
        let active_trial = org["trialEndsAt"]
            .as_str()
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()
            .context("Unexpected trial expiration")?
            .is_some_and(|end| end > chrono::Utc::now());
        let free = org["subscription"].is_null() && !active_trial;
        let teams = a.team_ids.unwrap_or_default();
        ensure!(
            !matches!(a.role, Role::Guest) || !teams.is_empty(),
            "Guest invitations require team IDs"
        );
        let role = serde_json::to_value(&a.role)?;
        let preview = json!({"workspace":self.org,"email":a.email,"requested_role":role,"effective_role":if free {json!("admin")}else{role.clone()},"team_ids":teams});
        if !a.apply.unwrap_or(false) {
            return Ok(preview);
        }
        ensure!(
            !free || matches!(a.role, Role::Admin),
            "No paid subscription found; explicitly select admin for a free-workspace invitation"
        );
        self.mutate("mutation($input:OrganizationInviteCreateInput!){result:organizationInviteCreate(input:$input){success organizationInvite{id email role}}}",json!({"input":{"email":a.email,"role":role,"teamIds":teams}})).await
    }
}
