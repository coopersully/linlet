use crate::{
    Proxy, Session,
    extra::{Batch, CopyIssues},
    graphql::Api,
};
use anyhow::{Context, Result, ensure};
use rmcp::model::CallToolRequestParams;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

fn validate_ids(ids: &[String]) -> Result<()> {
    ensure!(
        (1..=250).contains(&ids.len()),
        "Select between 1 and 250 issues"
    );
    ensure!(
        ids.iter().all(|s| !s.trim().is_empty())
            && ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
        "Supply distinct, nonempty issue IDs"
    );
    Ok(())
}
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .with_context(|| format!("Missing {key} in Linear response"))
}
fn nodes(v: &Value) -> Result<&Vec<Value>> {
    ensure!(
        v["pageInfo"]["hasNextPage"] != true,
        "More than one page of children or states; cannot safely process this selection"
    );
    v["nodes"]
        .as_array()
        .context("Missing nodes in Linear response")
}
fn order(parents: &BTreeMap<String, String>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut done = BTreeSet::new();
    while out.len() < parents.len() {
        let before = out.len();
        for (id, parent) in parents {
            if !done.contains(id) && (!parents.contains_key(parent) || done.contains(parent)) {
                done.insert(id.clone());
                out.push(id.clone());
            }
        }
        ensure!(out.len() > before, "Cycle in issue hierarchy");
    }
    Ok(out)
}

pub async fn batch(api: &Api, a: Batch, trash: bool) -> Result<Value> {
    validate_ids(&a.issue_ids)?;
    let mut rows = BTreeMap::new();
    let mut parents = BTreeMap::new();
    let mut children = BTreeSet::new();
    for id in &a.issue_ids {
        let r=api.query("query($id:String!){issue(id:$id){id identifier title archivedAt trashed parent{id} children(first:250,includeArchived:true){nodes{id identifier} pageInfo{hasNextPage}}}}",json!({"id":id})).await?;
        let x = &r["issue"];
        let uuid = string(x, "id")?.to_owned();
        parents.insert(
            uuid.clone(),
            x["parent"]["id"].as_str().unwrap_or("").into(),
        );
        if trash && x["trashed"] != true {
            for child in nodes(&x["children"])? {
                children.insert((
                    string(child, "id")?.to_owned(),
                    string(child, "identifier")?.to_owned(),
                ));
            }
        }
        ensure!(
            rows.insert(uuid, x.clone()).is_none(),
            "Same issue supplied twice under different identifiers"
        );
    }
    let outside: Vec<_> = children
        .into_iter()
        .filter(|(id, _)| !rows.contains_key(id))
        .map(|(_, key)| key)
        .collect();
    let mut ids = order(&parents)?;
    if trash {
        ids.reverse()
    }
    let mut plan = json!({"workspace":api.org,"issues":ids.iter().map(|id|json!({"id":id,"identifier":rows[id]["identifier"],"title":rows[id]["title"]})).collect::<Vec<_>>(),"children_outside_selection":outside,"applied":false});
    if !a.apply.unwrap_or(false) {
        return Ok(plan);
    }
    ensure!(
        outside.is_empty(),
        "Selected issues have children outside the batch: {}",
        outside.join(", ")
    );
    let doc = if trash {
        "mutation($id:String!){result:issueDelete(id:$id,permanentlyDelete:false){success}}"
    } else {
        "mutation($id:String!){result:issueUnarchive(id:$id){success}}"
    };
    let mut changed = Vec::new();
    for id in ids {
        if (trash && rows[&id]["trashed"] == true) || (!trash && rows[&id]["archivedAt"].is_null())
        {
            continue;
        }
        api.mutate(doc, json!({"id":id}))
            .await
            .with_context(|| format!("Stopped at {id}; confirmed changes: {changed:?}"))?;
        changed.push(id);
    }
    plan["applied"] = json!(true);
    plan["changed"] = json!(changed);
    Ok(plan)
}

async fn hosted(session: &Session, name: &'static str, args: Value) -> Result<Value> {
    let result = session
        .call_tool(
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    ensure!(result.is_error != Some(true), "Linear tool {name} failed");
    Ok(serde_json::from_str(
        &result
            .content
            .first()
            .and_then(|c| c.as_text())
            .context("Missing result text")?
            .text,
    )?)
}
// Linear accepts caller-assigned UUIDv4-shaped IDs. A stable source/team mapping
// makes two concurrent copies contend for the same server-side primary key.
fn copy_id(src: &str, team: &str) -> String {
    let hash = Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("urn:linlet:copy:{src}:{team}").as_bytes(),
    );
    let mut bytes = *hash.as_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    Uuid::from_bytes(bytes).to_string()
}
pub async fn copy(proxy: &Proxy, a: CopyIssues) -> Result<Value> {
    validate_ids(&a.issue_ids)?;
    let source = proxy.session(&a.source).await?;
    let from = crate::identity(&source).await?;
    let api = Api::verified(proxy, &a.destination).await?;
    ensure!(
        from["id"] != api.org["id"],
        "Source and destination resolve to the same workspace"
    );
    let dest = proxy.session(&a.destination).await?;
    let team=api.query("query($id:String!){team(id:$id){id name organization{id} states(first:250){nodes{id name type} pageInfo{hasNextPage}}}}",json!({"id":a.destination_team})).await?["team"].clone();
    api.check_id(string(&team["organization"], "id")?)?;
    let team_id = string(&team, "id")?;
    let states = nodes(&team["states"])?;
    let mut rows = BTreeMap::new();
    let mut parents = BTreeMap::new();
    let mut mapping = BTreeMap::new();
    let mut state_ids = BTreeMap::new();
    for id in &a.issue_ids {
        let x = hosted(
            &source,
            "get_issue",
            json!({"id":id,"includeRelations":true}),
        )
        .await?;
        let key = string(&x, "id")?.to_owned();
        let target = copy_id(string(&x, "uuid")?, team_id);
        let state = states
            .iter()
            .find(|s| s["name"] == x["status"] && s["type"] == x["statusType"])
            .or_else(|| states.iter().find(|s| s["type"] == x["statusType"]))
            .context("No compatible destination workflow state")?;
        state_ids.insert(key.clone(), state.clone());
        mapping.insert(key.clone(), target);
        parents.insert(key.clone(), x["parentId"].as_str().unwrap_or("").to_owned());
        ensure!(
            rows.insert(key, x).is_none(),
            "Same source issue supplied twice"
        );
    }
    let ids = order(&parents)?;
    let mut report = json!({"source":from,"destination":api.org,"team":team["name"],"applied":false,"issues":[]});
    let mut existing = BTreeMap::new();
    let lookup=api.query("query($ids:[ID!]!){issues(first:250,includeArchived:true,filter:{id:{in:$ids}}){nodes{id identifier url team{id} parent{id} archivedAt} pageInfo{hasNextPage}}}",json!({"ids":mapping.values().collect::<Vec<_>>()})).await?;
    for issue in nodes(&lookup["issues"])? {
        ensure!(
            issue["team"]["id"] == team_id && issue["archivedAt"].is_null(),
            "An existing copy was moved or archived; resolve it before retrying"
        );
        existing.insert(string(issue, "id")?.to_owned(), issue.clone());
    }
    for id in &ids {
        let x = &rows[id];
        let target = &mapping[id];
        let parent = mapping.get(&parents[id]);
        if let (Some(expected), Some(actual)) = (
            parent,
            existing
                .get(target)
                .and_then(|v| v["parent"]["id"].as_str()),
        ) {
            ensure!(
                expected == actual,
                "Existing copy of {id} has a different parent"
            );
        }
        let row = json!({"source":id,"title":x["title"],"destination_id":target,"destination_parent":parent,"destination_state":state_ids[id]["name"],"existing":existing.contains_key(target),"destination_identifier":existing.get(target).and_then(|v|v.get("identifier")),"destination_url":existing.get(target).and_then(|v|v.get("url"))});
        report["issues"].as_array_mut().unwrap().push(row);
    }
    if !a.apply.unwrap_or(false) {
        return Ok(report);
    }
    for (index, id) in ids.iter().enumerate() {
        let target = &mapping[id];
        if let Some(prior) = existing.get(target) {
            if let Some(parent) = mapping.get(&parents[id])
                && prior["parent"].is_null()
            {
                api.mutate("mutation($id:String!,$input:IssueUpdateInput!){result:issueUpdate(id:$id,input:$input){success}}",json!({"id":target,"input":{"parentId":parent}})).await?;
            }
            continue;
        }
        let x = &rows[id];
        let mut input = json!({"id":target,"teamId":team_id,"stateId":state_ids[id]["id"],"title":x["title"],"description":format!("{}\n\nOriginal issue: {} — {}\n{}",x["description"].as_str().unwrap_or(""),id,x["title"].as_str().unwrap_or(""),string(x,"url")?),"useDefaultTemplate":false});
        if let Some(parent) = mapping.get(&parents[id]) {
            input["parentId"] = json!(parent)
        }
        for (field, val) in [
            ("priority", &x["priority"]["value"]),
            ("dueDate", &x["dueDate"]),
            ("estimate", &x["estimate"]),
        ] {
            if !val.is_null() {
                input[field] = val.clone()
            }
        }
        let created=api.mutate("mutation($input:IssueCreateInput!){result:issueCreate(input:$input){success issue{id identifier url}}}",json!({"input":input})).await.with_context(||format!("Copy stopped at {id}. Retry the same selection to resume."))?;
        report["issues"][index]["destination_identifier"] = created["issue"]["identifier"].clone();
        report["issues"][index]["destination_url"] = created["issue"]["url"].clone();
    }
    for id in &ids {
        let target = &mapping[id];
        let relations = &rows[id]["relations"];
        let mut args = json!({"id":target});
        for field in ["blocks", "blockedBy", "relatedTo"] {
            if let Some(items) = relations[field].as_array() {
                let targets: Vec<_> = items
                    .iter()
                    .filter_map(|x| mapping.get(x["id"].as_str()?))
                    .collect();
                if !targets.is_empty() {
                    args[field] = json!(targets)
                }
            }
        }
        if let Some(other) = relations["duplicateOf"]["id"]
            .as_str()
            .and_then(|i| mapping.get(i))
        {
            args["duplicateOf"] = json!(other)
        }
        if args.as_object().unwrap().len() > 1 {
            hosted(&dest, "save_issue", args)
                .await
                .with_context(|| format!("Copies exist; retry to finish relationships for {id}"))?;
        }
    }
    report["applied"] = json!(true);
    Ok(report)
}
