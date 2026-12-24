use super::*;

fn booking() -> ElicitationRequest {
    parse_request(
        "notes",
        &json!({
            "message": "Book\u{202E} a table",
            "requestedSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "title": "Booking",
                "properties": {
                    "name": {"type": "string", "title": "Your name", "description": "As on\u{200B} the booking",
                             "minLength": 2, "maxLength": 20, "pattern": "^[A-Za-z ]+$"},
                    "email": {"type": "string", "format": "email", "default": "a@b.co"},
                    "seats": {"type": "integer", "minimum": 1, "maximum": 8},
                    "budget": {"type": "number", "minimum": 0.5},
                    "outside": {"type": "boolean", "default": false},
                    "size": {"type": "string", "enum": ["s", "l"], "enumNames": ["Small", "Large"]},
                    "room": {"type": "string", "oneOf": [{"const": "a", "title": "Atrium"}, {"const": "b"}]},
                    "extras": {"type": "array", "items": {"type": "string", "enum": ["bread", "water"]},
                               "minItems": 1, "maxItems": 2},
                    "courses": {"type": "array", "items": {"anyOf": [{"const": "e", "title": "Entree"}]}}
                },
                "required": ["name", "seats"]
            }
        }),
    )
    .expect("valid request")
}

fn by_name(name: &str) -> ElicitationField {
    booking()
        .fields
        .into_iter()
        .find(|field| field.name == name)
        .expect("field")
}

#[test]
fn a_restricted_schema_becomes_typed_fields() {
    let request = booking();
    assert_eq!(request.server_name, "notes");
    assert_eq!(request.message, "Book a table");
    assert_eq!(
        by_name("name"),
        ElicitationField {
            name: "name".into(),
            title: Some("Your name".into()),
            description: Some("As on the booking".into()),
            required: true,
            default: None,
            kind: FieldKind::Text {
                min_length: Some(2),
                max_length: Some(20),
                format: None,
                pattern: Some("^[A-Za-z ]+$".parse().unwrap()),
            },
        }
    );
    let email = by_name("email");
    assert_eq!(email.default, Some(json!("a@b.co")));
    assert!(!email.required);
    assert!(matches!(
        email.kind,
        FieldKind::Text {
            format: Some(TextFormat::Email),
            ..
        }
    ));
    assert_eq!(by_name("name").label(), "Your name");
    assert_eq!(by_name("seats").label(), "seats");
    assert!(request_without_fields().fields.is_empty());
}

#[test]
fn numbers_and_booleans_keep_their_limits() {
    assert_eq!(
        by_name("seats").kind,
        FieldKind::Number {
            integer: true,
            minimum: Some(1.0),
            maximum: Some(8.0)
        }
    );
    assert!(by_name("seats").required);
    assert_eq!(
        by_name("budget").kind,
        FieldKind::Number {
            integer: false,
            minimum: Some(0.5),
            maximum: None
        }
    );
    assert_eq!(by_name("outside").kind, FieldKind::Boolean);
}

#[test]
fn choices_keep_their_values_and_labels() {
    assert_eq!(
        by_name("size").kind,
        FieldKind::Choice(vec![option("s", "Small"), option("l", "Large")])
    );
    assert_eq!(
        by_name("room").kind,
        FieldKind::Choice(vec![option("a", "Atrium"), option("b", "b")])
    );
    assert_eq!(
        by_name("extras").kind,
        FieldKind::MultiChoice {
            options: vec![option("bread", "bread"), option("water", "water")],
            min_items: Some(1),
            max_items: Some(2),
        }
    );
    assert_eq!(
        by_name("courses").kind,
        FieldKind::MultiChoice {
            options: vec![option("e", "Entree")],
            min_items: None,
            max_items: None,
        }
    );
}

#[test]
fn values_sent_back_are_the_servers_exact_text() {
    let exact = "l\u{202E}g \u{200B}";
    for spec in [
        json!({"type": "string", "enum": [exact], "default": exact}),
        json!({"type": "string", "oneOf": [{"const": exact}], "default": exact}),
    ] {
        let choice = field(spec);
        assert_eq!(choice.kind, FieldKind::Choice(vec![option(exact, "lg ")]));
        for typed in ["1", ""] {
            let answer = choice.parse_answer(typed).unwrap().unwrap();
            let content = Map::from_iter([("value".to_string(), answer)]);
            let sent = ElicitationResponse::Accept(content).into_result();
            assert_eq!(
                sent["content"]["value"].as_str().unwrap().as_bytes(),
                exact.as_bytes()
            );
        }
    }
}

#[test]
fn requests_outside_the_restricted_form_are_refused() {
    let refused = |params: Value, expected: &str| {
        let err = parse_request("notes", &params).expect_err(expected);
        assert!(err.contains(expected), "{err} should mention {expected}");
    };
    refused(json!({}), "no message");
    refused(json!({"message": "m"}), "no requestedSchema");
    let schema = |schema: Value| json!({"message": "m", "requestedSchema": schema});
    refused(
        schema(json!({"type": "object", "properties": {}, "additionalProperties": false})),
        "uses 'additionalProperties'",
    );
    refused(
        schema(json!({"type": "array", "properties": {}})),
        "type object",
    );
    refused(schema(json!({"properties": {}})), "type object");
    refused(
        schema(json!({"type": "object"})),
        "properties must be an object",
    );
    let props = json!({"a": {"type": "string"}});
    refused(
        schema(json!({"type": "object", "properties": props, "required": "a"})),
        "required must be a list",
    );
    refused(
        schema(json!({"type": "object", "properties": props, "required": ["b"]})),
        "names \"b\", which is not a property",
    );
    refused(
        schema(json!({"type": "object", "properties": props, "required": [1]})),
        "names 1",
    );
}

fn refused(spec: Value, expected: &str) {
    let err = one_field(spec).expect_err(expected);
    assert!(err.contains(expected), "{err} should mention {expected}");
    assert!(err.starts_with("property 'value'"), "{err}");
}

#[test]
fn fields_outside_the_restricted_form_are_refused() {
    refused(json!(1), "must be a schema object");
    refused(json!({"type": "string", "title": 5}), "title must be text");
    refused(
        json!({"type": "string", "description": 5}),
        "description must be text",
    );
    refused(
        json!({"type": "object", "properties": {}}),
        "must have type string",
    );
    refused(json!({"title": "No type"}), "must have type string");
    refused(
        json!({"type": "string", "properties": {}}),
        "uses 'properties'",
    );
    refused(
        json!({"type": "string", "format": "phone"}),
        "unsupported format \"phone\"",
    );
    refused(
        json!({"type": "string", "format": 3}),
        "unsupported format 3",
    );
    refused(
        json!({"type": "string", "pattern": 5}),
        "pattern must be text",
    );
    refused(
        json!({"type": "string", "pattern": "("}),
        "unusable pattern",
    );
    refused(
        json!({"type": "string", "pattern": "^a\u{202E}b$"}),
        "pattern has hidden or control characters",
    );
    refused(
        json!({"type": "string", "minLength": -1}),
        "minLength must be a whole number",
    );
    refused(
        json!({"type": "string", "maxLength": 1.5}),
        "maxLength must be a whole number",
    );
    refused(
        json!({"type": "number", "multipleOf": 2}),
        "uses 'multipleOf'",
    );
}

#[test]
fn number_and_array_fields_outside_the_restricted_form_are_refused() {
    refused(
        json!({"type": "integer", "maximum": 9_007_199_254_740_992_i64}),
        "maximum is outside the supported numeric range",
    );
    refused(
        json!({"type": "integer", "minimum": "1"}),
        "minimum must be a number",
    );
    refused(
        json!({"type": "number", "maximum": true}),
        "maximum must be a number",
    );
    refused(json!({"type": "boolean", "enum": [true]}), "uses 'enum'");
    refused(
        json!({"type": "array", "uniqueItems": true, "items": {"enum": ["a"]}}),
        "uses 'uniqueItems'",
    );
    refused(json!({"type": "array"}), "items must be a schema object");
    refused(
        json!({"type": "array", "items": {"type": "string", "enum": ["a"], "pattern": "x"}}),
        "items uses 'pattern'",
    );
    refused(
        json!({"type": "array", "items": {"type": "number", "enum": ["1"]}}),
        "items must be text choices",
    );
    refused(
        json!({"type": "array", "items": {"enum": ["a"]}, "minItems": "1"}),
        "minItems must be a whole number",
    );
    refused(
        json!({"type": "array", "items": {"enum": ["a"]}, "maxItems": -2}),
        "maxItems must be a whole number",
    );
    refused(
        json!({"type": "array", "items": {"type": "string"}}),
        "items.anyOf must be a list",
    );
    refused(
        json!({"type": "string", "enum": "a"}),
        "enum must be a list",
    );
    refused(
        json!({"type": "string", "enum": ["a", "b"], "enumNames": ["A"]}),
        "enumNames must name each enum value",
    );
}

#[test]
fn choice_fields_outside_the_restricted_form_are_refused() {
    refused(
        json!({"type": "string", "enum": ["a"], "enumNames": "A"}),
        "enumNames must name each enum value",
    );
    refused(
        json!({"type": "string", "enum": [1]}),
        "enum values must be text",
    );
    refused(
        json!({"type": "string", "enum": ["a"], "enumNames": [1]}),
        "enumNames must be text",
    );
    refused(json!({"type": "string", "enum": []}), "offers no choices");
    refused(
        json!({"type": "string", "oneOf": {}}),
        "oneOf must be a list",
    );
    refused(
        json!({"type": "string", "oneOf": [1]}),
        "entries must be objects",
    );
    refused(
        json!({"type": "string", "oneOf": [{"const": "a", "pattern": "x"}]}),
        "oneOf uses 'pattern'",
    );
    refused(
        json!({"type": "string", "oneOf": [{"title": "A"}]}),
        "need a text const",
    );
    refused(
        json!({"type": "string", "oneOf": [{"const": "a", "title": 1}]}),
        "title must be text",
    );
    refused(
        json!({"type": "integer", "default": 1.5}),
        "default that must be a whole number",
    );
    refused(
        json!({"type": "string", "enum": ["a"], "default": "b"}),
        "default that is not one of",
    );
}

#[test]
fn forms_obey_the_field_choice_and_text_limits() {
    let fields = |n| {
        (0..n)
            .map(|i| (format!("field-{i}"), json!({"type":"string"})))
            .collect::<Map<_, _>>()
    };
    let form = |n| request(json!({"type": "object", "properties": fields(n)}));
    assert!(form(64).is_ok());
    assert!(form(65).is_err());
    let choices = |n| (0..n).map(|i| format!("item-{i}")).collect::<Vec<_>>();
    let menu = |n| one_field(json!({"type":"string","enum":choices(n)}));
    assert!(menu(256).is_ok());
    assert!(menu(257).is_err());
    let message = |n| {
        parse_request(
            "notes",
            &json!({
                "message":"a".repeat(n), "requestedSchema":{"type":"object","properties":{}}
            }),
        )
    };
    assert!(message(4096).is_ok());
    assert!(message(4097).is_err());
    let many = |n| {
        one_field(json!({"type":"string","enum": (0..n)
        .map(|i| format!("{i:04}{}", "b".repeat(4092))).collect::<Vec<_>>() }))
    };
    assert!(many(15).is_ok());
    assert!(many(16).is_err());
}

#[test]
fn text_limits_include_names_labels_and_titled_choices() {
    let long = "x".repeat(4097);
    assert!(
        request(json!({"type":"object","properties":{(long.as_str()): {"type":"string"}}}))
            .is_err()
    );
    assert!(one_field(json!({"type":"string","title":long})).is_err());
    let choices = vec![json!({"const":"x"}); 257];
    assert!(one_field(json!({"type":"string","oneOf": choices})).is_err());
    assert!(one_field(json!({"type":"array","items":{"anyOf":choices}})).is_err());
}

#[test]
fn contradictory_ranges_and_mixed_choice_shapes_are_refused() {
    for spec in [
        json!({"type":"number","minimum":5,"maximum":4}),
        json!({"type":"string","minLength":5,"maxLength":4}),
        json!({"type":"array","minItems":2,"maxItems":1,"items":{"enum":["a","b"]}}),
        json!({"type":"string","enum":["a"],"oneOf":[{"const":"b"}]}),
        json!({"type":"array","items":{"enum":["a"],"anyOf":[{"const":"b"}]}}),
        json!({"type":"string","oneOf":[{"const":"a"}],"enumNames":["label"]}),
        json!({"type":"string","enumNames":["label"]}),
        json!({"type":"string","enum":["a"],"pattern":"b"}),
    ] {
        assert!(one_field(spec.clone()).is_err(), "{spec}");
    }
    for spec in [
        json!({"type":"number","minimum":5,"maximum":5}),
        json!({"type":"string","minLength":5,"maxLength":5}),
        json!({"type":"array","minItems":1,"maxItems":1,"items":{"enum":["a"]}}),
    ] {
        assert!(one_field(spec.clone()).is_ok(), "{spec}");
    }
}

#[test]
fn field_name_checks_match_the_visible_question() {
    let hidden = "\u{200b}";
    let name = ["pass", "wo", "rd"].join(hidden);
    let error =
        request(json!({"type":"object","properties":{name: {"type":"string"}}})).unwrap_err();
    assert!(error.contains("looks like a secret"));
    assert!(!error.contains(hidden));
    let question =
        request(json!({"type":"object","properties":{"name":{"type":"string"}}})).unwrap();
    let answer = json!({"sp\u{200b}are": 0});
    let err = question
        .check_answer(answer.as_object().unwrap())
        .unwrap_err();
    assert_eq!(err, "'spare' was not requested");
}

#[test]
fn patterns_refuse_literal_controls_but_accept_visible_escapes() {
    for pattern in ["x\ty", "x\ny", "x\ry"] {
        refused(
            json!({"type": "string", "pattern": pattern}),
            "pattern has hidden or control characters",
        );
    }
    assert!(one_field(json!({"type": "string", "pattern": r"x\ty"})).is_ok());
}

#[test]
fn fields_that_look_like_secrets_are_refused() {
    for name in [
        "password",
        "userPassword",
        "api_key",
        "apiKey",
        "APIKey",
        "x-auth-token",
        "Client Secret",
        "card number",
        "cvv",
        "OTP code",
        "access_key_id",
        "passphrase",
        "auth2Token",
        "Bank PIN",
        "One-time code",
        "onetime_code",
        "TOTP",
        "MFA code",
        "2FA code",
        "Seed phrase",
        "recovery_code",
        "recoveryCodes",
        "passwords",
        "apiKeys",
    ] {
        let err = request(json!({"type": "object", "properties": {name: {"type": "string"}}}))
            .expect_err(name);
        assert!(err.contains("looks like a secret"), "{name}: {err}");
    }
    for name in [
        "username",
        "email",
        "seats",
        "keyboard",
        "api",
        "tokenizer",
        "recoveryNotes",
        "Key",
    ] {
        assert!(
            request(json!({"type": "object", "properties": {name: {"type": "string"}}})).is_ok(),
            "{name} should be allowed"
        );
    }
    let err = one_field(json!({"type": "string", "title": "Your password"})).unwrap_err();
    assert!(err.contains("looks like a secret"), "{err}");
    let err = one_field(json!({"type": "string", "description": "Your API key"})).unwrap_err();
    assert!(err.contains("looks like a secret"), "{err}");
    assert!(one_field(json!({"type": "string", "description": "Your keyboard layout"})).is_ok());
    for key in ["title", "description"] {
        let err = one_field(json!({"type": "string", key: "Your recovery codes"})).unwrap_err();
        assert!(err.contains("looks like a secret"), "{err}");
    }
    let err = one_field(json!({"type": "string", "format": "password"})).unwrap_err();
    assert!(err.contains("looks like a secret"), "{err}");
}
