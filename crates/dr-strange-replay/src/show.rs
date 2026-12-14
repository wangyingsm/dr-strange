//! `show`: one run's messages whole, or one of them.
//!
//! The run is read along its own path, as `diverge` walks it, so messages it
//! shares with other runs are shown as this run reached them. The environment
//! is named by its tools and the size of its system prompt.

use dr_strange_core::{Dir, PlaneHandle};
use serde_json::Value;

use crate::diverge::{Quote, message, task_line};
use crate::error::Result;
use crate::fold::OF;
use crate::path::Paths;
use crate::runs::{declared_name, int, text};

/// The run keyed `run` in `plane`: its messages whole, or with `step` only
/// message `step`, counted from 1 as `diverge` counts them.
pub fn show(plane: &PlaneHandle<'_>, run: &str, step: Option<usize>) -> Result<String> {
    let name = plane.name()?;
    let Some(node) = plane.node_by_key(run)? else {
        return Ok(format!(
            "`{name}`: no run is keyed `{run}`\nnext: `runs` lists every run with its key\n"
        ));
    };
    let Some(of) = plane
        .neighbors(node.id, Dir::Out, Some(OF))?
        .first()
        .copied()
    else {
        return Ok(format!("`{name}`: run `{run}` has no task\n"));
    };
    let task = plane.node(of.node)?;
    let path = Paths::new(plane).of_run(run.to_string(), of.node)?;
    let messages = path.nodes.len().saturating_sub(2);
    let mut out = format!(
        "`{name}` · {run} · {} · {} call(s) · {} · {} message(s)\n",
        task.as_ref()
            .and_then(|t| t.external_key.as_deref())
            .unwrap_or_default(),
        int(&node, "calls"),
        text(&node, "model"),
        messages
    );
    let session = declared_name(&node);
    if !session.is_empty() {
        out.push_str(&format!("  session `{session}`\n"));
    }
    if let Some(task) = &task {
        out.push_str(&format!(
            "  {}\n",
            task_line(&text(task, "text"), Quote::default())
        ));
    }
    match step {
        Some(n) if n == 0 || n > messages => {
            out.push_str(&format!(
                "\nno message {n}: this run has messages 1 to {messages}\n"
            ));
            return Ok(out);
        }
        Some(n) => {
            let Some(node) = plane.node(path.nodes[n + 1])? else {
                return Ok(out);
            };
            out.push_str(&format!(
                "\nmessage {n} · {}\n",
                message(&node, Quote::Whole)
            ));
        }
        None => {
            if let Some(env) = path.nodes.get(1)
                && let Some(env) = plane.node(*env)?
            {
                out.push_str(&format!("\nthe environment · {}\n", environment(&env)));
            }
            for (i, id) in path.nodes.iter().enumerate().skip(2) {
                if let Some(node) = plane.node(*id)? {
                    out.push_str(&format!(
                        "\nmessage {} · {}\n",
                        i - 1,
                        message(&node, Quote::Whole)
                    ));
                }
            }
        }
    }
    out.push_str(&format!(
        "\nnext: `diverge {}` shows where this task's runs split\n",
        task.and_then(|t| t.external_key).unwrap_or_default()
    ));
    Ok(out)
}

/// An environment: its tools by name and the size of its system prompt.
fn environment(env: &dr_strange_core::NodeRecord) -> String {
    let names: Vec<String> = match serde_json::from_str::<Value>(&text(env, "tools")) {
        Ok(Value::Array(defs)) => defs
            .iter()
            .map(|d| d["name"].as_str().unwrap_or_default().to_string())
            .collect(),
        _ => Vec::new(),
    };
    format!(
        "{} tool(s){}; system prompt of {} char(s)",
        names.len(),
        if names.is_empty() {
            String::new()
        } else {
            format!(" [{}]", names.join(", "))
        },
        text(env, "system").chars().count()
    )
}
