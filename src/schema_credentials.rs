//! Credential metadata never exposes hashes; issuance returns a secret once.
use super::*;
pub(super) fn add(schemas: &mut Value) {
    let name = json!({"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"});
    let revision = json!({"type":"string","pattern":"^[0-9]+$","maxLength":20});
    let timestamp = json!({"type":"string","format":"date-time","maxLength":40});
    let expiry = json!({"type":["string","null"],"format":"date-time","maxLength":40});
    let scopes = json!({"type":"array","minItems":1,"maxItems":crate::permissions::SCOPES.len(),"uniqueItems":true,"items":{"enum":crate::permissions::SCOPES}});
    let networks = json!({"type":"array","maxItems":4,"uniqueItems":true,"items":uuid_schema()});
    let resources =
        json!({"type":"array","maxItems":1000,"uniqueItems":true,"items":uuid_schema()});
    schemas["Credential"] = object(
        json!({"principal":name,"revision":revision,"scopes":scopes,"networks":networks,"resources":resources,"expires_at":expiry,"created_at":expiry,"revoked":{"type":"boolean"},"source":{"enum":["managed","provisioned"]}}),
        &[
            "principal",
            "revision",
            "scopes",
            "networks",
            "resources",
            "expires_at",
            "created_at",
            "revoked",
            "source",
        ],
    );
    schemas["BootstrapState"] = object(
        json!({"principal":{"const":"admin"},"revision":revision,"credential":{"oneOf":[reference("Credential"),{"type":"null"}]}}),
        &["principal", "revision", "credential"],
    );
    schemas["CredentialList"] = object(
        json!({"items":{"type":"array","maxItems":65,"items":reference("Credential")},"next_cursor":{"type":"null"}}),
        &["items", "next_cursor"],
    );
    let mut issue_name = name.clone();
    issue_name["not"] = json!({"enum":["admin","mqtt"]});
    schemas["CredentialIssue"] = object(
        json!({"request_id":uuid_schema(),"admit_before":timestamp,"principal":issue_name,"scopes":scopes,"networks":networks,"resources":resources,"expires_at":expiry}),
        &["request_id", "admit_before", "principal", "scopes"],
    );
    schemas["CredentialRotate"] = object(
        json!({"request_id":uuid_schema(),"admit_before":timestamp,"expected_revision":revision,"expires_at":expiry,"clear_expiry":{"type":"boolean","default":false}}),
        &["request_id", "admit_before", "expected_revision"],
    );
    schemas["CredentialRotate"]["not"] = json!({"required":["clear_expiry","expires_at"],"properties":{"clear_expiry":{"const":true},"expires_at":{"type":"string"}}});
    schemas["CredentialReceipt"] = object(
        json!({"operation_id":uuid_schema(),"credential":reference("Credential"),"secret_available":{"type":"boolean"},"token":{"type":"string","pattern":"^[0-9a-f]{64}$"}}),
        &["operation_id", "credential", "secret_available"],
    );
    schemas["CredentialReceipt"]["oneOf"] = json!([
        {"properties":{"secret_available":{"const":true}},"required":["token"]},
        {"properties":{"secret_available":{"const":false}},"not":{"required":["token"]}}
    ]);
    let password = json!({"type":"string","minLength":crate::browser_password::MIN_CHARS,"maxLength":crate::browser_password::MAX_CHARS});
    let code = json!({"type":"string","maxLength":64});
    schemas["SignInStatus"] = object(
        json!({"password_set":{"type":"boolean"},"open_access":{"type":"boolean"},"setup_code_required":{"type":"boolean"},"setup_code_active":{"type":"boolean"},"password_min_length":{"type":"integer"},"password_max_length":{"type":"integer"}}),
        &[
            "password_set",
            "open_access",
            "setup_code_required",
            "setup_code_active",
            "password_min_length",
            "password_max_length",
        ],
    );
    schemas["PasswordSetup"] = object(
        json!({"setup_code":code,"password":password,"open_access":{"type":"boolean","default":false}}),
        &[],
    );
    schemas["PasswordSetup"]["oneOf"] = json!([
        {"required":["password"],"properties":{"open_access":{"const":false}}},
        {"required":["open_access"],"properties":{"open_access":{"const":true}},"not":{"required":["password"]}}
    ]);
    schemas["PasswordSignIn"] = object(
        json!({"password":{"type":"string","maxLength":crate::browser_password::MAX_CHARS}}),
        &["password"],
    );
    schemas["PasswordChange"] = object(
        json!({"current_password":{"type":"string","maxLength":crate::browser_password::MAX_CHARS},"new_password":password,"open_access":{"type":"boolean","default":false}}),
        &[],
    );
    schemas["PasswordChange"]["oneOf"] = schemas["PasswordSetup"]["oneOf"].clone();
    schemas["PasswordChange"]["oneOf"][0]["required"] = json!(["new_password"]);
    schemas["PasswordChange"]["oneOf"][1]["not"] = json!({"required":["new_password"]});
    schemas["SetupCode"] = object(
        json!({"setup_code":{"type":"string","pattern":"^[A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4}$"},"expires_at":timestamp,"password_set":{"type":"boolean"}}),
        &["setup_code", "expires_at", "password_set"],
    );
    schemas["Operation"]["properties"]["target"] = json!({"oneOf":[reference("Target"),object(json!({"kind":{"const":"principal"},"id":name}),&["kind","id"])]});
}
pub(super) fn paths(paths: &mut Value) {
    paths["/api/v1/credentials"] = json!({"get":operation("List public credential metadata; administrator only","200",reference("CredentialList")),"post":operation("Issue a scoped credential; administrator only; secret returned once","200",reference("CredentialReceipt"))});
    paths["/api/v1/credentials"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("CredentialIssue"))});
    paths["/api/v1/credentials/{principal}"] = json!({"parameters":[parameter("principal","path",true,json!({"type":"string","maxLength":64}))],"get":operation("Read credential metadata; administrator only","200",reference("Credential"))});
    for path in [
        "/api/v1/credentials/{principal}/rotate",
        "/api/v1/credentials/bootstrap",
    ] {
        paths[path] = json!({"post":operation(if path.ends_with("bootstrap"){"Recover administrator token using local Unix UID authority only"}else{"Rotate token without changing principal/grants; administrator only"},"200",reference("CredentialReceipt"))});
        paths[path]["post"]["requestBody"] =
            json!({"required":true,"content":content(reference("CredentialRotate"))});
        if path.contains("{principal}") {
            paths[path]["parameters"] = json!([parameter(
                "principal",
                "path",
                true,
                json!({"type":"string","maxLength":64})
            )]);
        } else {
            paths[path]["post"]["x-transport"] =
                json!("Unix socket; root or configured administrator UID");
        }
    }
    paths["/api/v1/credentials/bootstrap"]["get"] = operation(
        "Read bootstrap revision using protected local Unix UID authority",
        "200",
        reference("BootstrapState"),
    );
    paths["/api/v1/credentials/bootstrap"]["get"]["x-transport"] =
        json!("Unix socket; root or configured administrator UID");
    paths["/api/v1/credentials/setup-code"] = json!({"post":operation("Issue a 30-minute web UI setup code for choosing a new administrator password","200",reference("SetupCode"))});
    paths["/api/v1/credentials/setup-code"]["post"]["x-transport"] =
        json!("Unix socket; root or configured administrator UID");
    paths["/api/v1/session/setup"] = json!({"get":operation("Report whether the administrator password exists and a setup code is active; web UI only","200",reference("SignInStatus")),"post":operation("Make the first choice (from a local-network address without a code) or claim a setup code; set the administrator password or open access and open a browser session","200",reference("Session"))});
    paths["/api/v1/session/setup"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("PasswordSetup"))});
    paths["/api/v1/session/password"] = json!({"post":operation("Open an administrator browser session with the password","200",reference("Session"))});
    paths["/api/v1/session/password"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("PasswordSignIn"))});
    paths["/api/v1/session/open"] = json!({"post":operation("Open an administrator browser session when the owner chose open access","200",reference("Session"))});
    for path in [
        "/api/v1/session/setup",
        "/api/v1/session/password",
        "/api/v1/session/open",
    ] {
        for method in ["get", "post"] {
            if paths[path].get(method).is_some() {
                paths[path][method]["security"] = json!([]);
            }
        }
    }
    paths["/api/v1/session/password/change"] = json!({"post":operation("Change the administrator password; ends other password sessions and returns a replacement session","200",reference("Session"))});
    paths["/api/v1/session/password/change"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("PasswordChange"))});
}
