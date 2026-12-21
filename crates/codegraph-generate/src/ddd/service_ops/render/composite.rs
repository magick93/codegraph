//! The composite service-op arm (issue #1104): each step's non-committing
//! `_exec_in` callable runs on the request's ONE unit of work, in order. A
//! later step's bound members are filled from an earlier step's record id;
//! an error in any step returns before the unit commits, which rolls every
//! earlier step back.

use super::super::types::{CompositePlan, ServiceOpRoute};

/// The `composite` arm.
pub(super) fn composite_block(op: &ServiceOpRoute, plan: &CompositePlan) -> String {
    let keys: Vec<String> = plan
        .steps
        .iter()
        .map(|s| format!("\"{}\"", s.key))
        .collect();
    let mut block = format!(
        concat!(
            "    // Composite service operation (issue #1104): the steps run in order on\n",
            "    // this request's one unit of work; an error in any step returns before the\n",
            "    // commit and rolls every earlier step back.\n",
            "    let mut steps = match body {{\n",
            "        Some(Json(serde_json::Value::Object(map))) => map,\n",
            "        _ => {{\n",
            "            return Err(AppError::validation(\n",
            "                \"Invalid request body\",\n",
            "                vec![crate::error::FieldError {{\n",
            "                    field: \"body\".to_string(),\n",
            "                    message: \"the body is an object keyed by step: {list}\".to_string(),\n",
            "                }}],\n",
            "            )\n",
            "            .with_correlation_id(correlation_id));\n",
            "        }}\n",
            "    }};\n",
            "    if let Some(unknown) = steps.keys().find(|key| ![{keys}].contains(&key.as_str())) {{\n",
            "        return Err(AppError::validation(\n",
            "            \"Invalid request body\",\n",
            "            vec![crate::error::FieldError {{\n",
            "                field: unknown.clone(),\n",
            "                message: \"not a step of `{op}`\".to_string(),\n",
            "            }}],\n",
            "        )\n",
            "        .with_correlation_id(correlation_id));\n",
            "    }}\n",
        ),
        list = plan
            .steps
            .iter()
            .map(|s| s.key.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        keys = keys.join(", "),
        op = op.op_name,
    );
    if plan.begin_unit {
        block.push_str(concat!(
            "    // The steps' one-statement writes must join this unit's transaction,\n",
            "    // so it begins before the first of them (issue #1104).\n",
            "    unit.begin_now().await\n",
            "        .map_err(|e| AppError::from_db_error(e).with_correlation_id(correlation_id))?;\n",
        ));
    }
    for step in &plan.steps {
        let input = format!("{}_input", step.local);
        block.push_str(&format!(
            concat!(
                "    // Step `{label}`.\n",
                "    let {mutable}{input} = steps.remove(\"{key}\").ok_or_else(|| {{\n",
                "        AppError::validation(\n",
                "            \"Invalid request body\",\n",
                "            vec![crate::error::FieldError {{\n",
                "                field: \"{key}\".to_string(),\n",
                "                message: \"the step's input is required\".to_string(),\n",
                "            }}],\n",
                "        )\n",
                "        .with_correlation_id(correlation_id)\n",
                "    }})?;\n",
            ),
            label = step.label,
            mutable = if step.bindings.is_empty() { "" } else { "mut " },
            input = input,
            key = step.key,
        ));
        if !step.bindings.is_empty() {
            block.push_str(&format!(
                concat!(
                    "    let Some({input}_object) = {input}.as_object_mut() else {{\n",
                    "        return Err(AppError::validation(\n",
                    "            \"Invalid request body\",\n",
                    "            vec![crate::error::FieldError {{\n",
                    "                field: \"{key}\".to_string(),\n",
                    "                message: \"the step's input is an object\".to_string(),\n",
                    "            }}],\n",
                    "        )\n",
                    "        .with_correlation_id(correlation_id));\n",
                    "    }};\n",
                ),
                input = input,
                key = step.key,
            ));
            for binding in &step.bindings {
                block.push_str(&format!(
                    concat!(
                        "    if {input}_object.contains_key(\"{member}\") {{\n",
                        "        return Err(AppError::validation(\n",
                        "            \"Invalid request body\",\n",
                        "            vec![crate::error::FieldError {{\n",
                        "                field: \"{key}.{member}\".to_string(),\n",
                        "                message: \"filled from step `{from}`; leave it out\".to_string(),\n",
                        "            }}],\n",
                        "        )\n",
                        "        .with_correlation_id(correlation_id));\n",
                        "    }}\n",
                        "    {input}_object.insert(\"{member}\".to_string(), serde_json::json!({from_local}.id));\n",
                    ),
                    input = input,
                    key = step.key,
                    member = binding.member,
                    from = binding.from,
                    from_local = binding.from_local,
                ));
            }
        }
        block.push_str(&format!(
            "    let {local} = {exec_in}(&unit, state.clone(), api_key_info.clone(), headers.clone(), Some(Json({input}))).await?;\n",
            local = step.local,
            exec_in = step.exec_in,
            input = input,
        ));
    }
    block.push_str(&plan.publish);
    block.push_str("    Ok((StatusCode::CREATED, Json(serde_json::json!({\n        \"data\": {\n");
    for step in &plan.steps {
        block.push_str(&format!("            \"{}\": {},\n", step.key, step.local));
    }
    block.push_str(concat!(
        "        },\n",
        "        \"meta\": { \"correlation_id\": correlation_id.to_string() }\n",
        "    }))).into_response())",
    ));
    block
}
