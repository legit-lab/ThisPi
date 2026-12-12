use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::shared::{endpoint, error_message, failure, post_classifier_request, required_number};
use super::{
    ClassifierAnswer, ClassifierApi, ClassifierContext, ClassifierOptions, ClassifierQuestion, ClassifierResult,
};
use crate::request::parse_pi_usage;
use crate::retry::ProviderRequestError;
use crate::types::Model;

const LABEL: &str = "Pi Decision";

pub(super) struct PiDecision;

impl ClassifierApi for PiDecision {
    fn classify(
        &self,
        model: &Model,
        context: &ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        let (model, context) = (model.clone(), context.clone());
        Box::pin(async move {
            let mut output = ClassifierResult::new(&model);
            if let Err(error) = run(&model, &context, &options, &mut output).await {
                output.fail(error_message(&error, Some("Pi Decision error")), options.request.cancel.is_cancelled());
            }
            output
        })
    }
}

async fn run(
    model: &Model,
    context: &ClassifierContext,
    options: &ClassifierOptions,
    output: &mut ClassifierResult,
) -> Result<(), ProviderRequestError> {
    let mut wire = json!({"state": context.state, "questions": context.questions});
    if context.has_images() {
        if !model.supports_images() {
            return Err(failure(format!("{LABEL} model {} does not support image input", model.id)));
        }
        wire["images"] = json!(context.images);
    }
    let mut body = json!({"model": model.id, "context": wire});
    if let Some(session_id) = &options.session_id {
        body["options"] = json!({"sessionId": session_id});
    }
    let body =
        post_classifier_request(LABEL, endpoint(&model.base_url, "decision"), model, body, &options.request, &[])
            .await?;
    output.response_id = body["responseId"].as_str().filter(|id| !id.is_empty()).map(str::to_owned);
    output.usage = parse_pi_usage(body.get("usage"), model);
    let answers =
        body["answers"].as_object().ok_or_else(|| failure(format!("{LABEL} returned an unexpected response")))?;
    for (id, question) in context.questions.iter() {
        let raw = answers.get(id).ok_or_else(|| failure(format!("{LABEL} did not return an answer for {id}")))?;
        output.answers.insert(id, answer(id, question, raw)?);
    }
    Ok(())
}

fn unit(value: Option<&Value>, field: &str) -> Result<f64, ProviderRequestError> {
    let number = required_number(LABEL, value, field)?;
    if !(0.0..=1.0).contains(&number) {
        return Err(failure(format!("{LABEL} returned out-of-range {field}: {number}")));
    }
    Ok(number)
}

fn answer(id: &str, question: &ClassifierQuestion, raw: &Value) -> Result<ClassifierAnswer, ProviderRequestError> {
    if !raw.is_object() {
        return Err(failure(format!("{LABEL} returned an invalid answer for {id}")));
    }
    let kind = raw["type"].as_str();
    let wrong = |kind| failure(format!("{LABEL} did not return a {kind} answer for {id}"));
    let confidence = || unit(raw.get("confidence"), &format!("confidence for {id}"));
    match question {
        ClassifierQuestion::Choice { criteria, .. } if kind == Some("choice") => {
            let choice = raw["choice"].as_str().ok_or_else(|| wrong("choice"))?;
            if !criteria.contains_key(choice) {
                return Err(failure(format!("{LABEL} returned unknown choice \"{choice}\" for {id}")));
            }
            let probabilities = raw["probabilities"]
                .as_object()
                .ok_or_else(|| failure(format!("{LABEL} returned invalid probabilities for {id}")))?;
            let probabilities = probabilities
                .iter()
                .map(|(key, value)| {
                    if !criteria.contains_key(key) {
                        return Err(failure(format!(
                            "{LABEL} returned unknown choice \"{key}\" in probabilities for {id}"
                        )));
                    }
                    Ok((key.as_str(), unit(Some(value), &format!("probability for {id}.{key}"))?))
                })
                .collect::<Result<_, _>>()?;
            Ok(ClassifierAnswer::Choice { choice: choice.into(), probabilities, confidence: confidence()? })
        }
        ClassifierQuestion::Score { criteria, .. } if kind == Some("score") => {
            let score = required_number(LABEL, raw.get("score"), &format!("score for {id}"))?;
            if !(0.0..=criteria.len().saturating_sub(1) as f64).contains(&score) {
                return Err(failure(format!("{LABEL} returned out-of-range score for {id}: {score}")));
            }
            Ok(ClassifierAnswer::Score { score, confidence: confidence()? })
        }
        ClassifierQuestion::Bool { .. } if kind == Some("bool") => {
            Ok(ClassifierAnswer::Bool { probability: unit(raw.get("probability"), &format!("probability for {id}"))? })
        }
        ClassifierQuestion::Choice { .. } => Err(wrong("choice")),
        ClassifierQuestion::Score { .. } => Err(wrong("score")),
        ClassifierQuestion::Bool { .. } => Err(wrong("bool")),
    }
}
