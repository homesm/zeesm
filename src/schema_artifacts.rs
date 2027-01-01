use super::*;
pub(super) fn add(schemas: &mut Value) {
    schemas["Artifact"] = object(
        json!({"artifact_id":uuid_schema(),"kind":{"enum":["ota","profile","backup_import","backup_export"]},
        "length":{"type":"integer","minimum":1,"maximum":134217728},"sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},
        "created_at":{"type":"string","format":"date-time"},"expires_at":{"type":"string","format":"date-time"},"download_allowed":{"type":"boolean"}}),
        &[
            "artifact_id",
            "kind",
            "length",
            "sha256",
            "created_at",
            "expires_at",
            "download_allowed",
        ],
    );
    schemas["Artifact"]["allOf"] = json!([
        {"if":{"properties":{"kind":{"const":"ota"}}},"then":{"properties":{"length":{"maximum":33554432}}}},
        {"if":{"properties":{"kind":{"const":"profile"}}},"then":{"properties":{"length":{"maximum":67108864}}}},
        {"if":{"properties":{"kind":{"const":"backup_import"}}},"then":{"properties":{"download_allowed":{"const":false}}},"else":{"properties":{"download_allowed":{"const":true}}}}
    ]);
}
pub(super) fn paths(paths: &mut Value) {
    let mut upload = operation(
        "Stage a bounded artifact; its hash does not establish authenticity or compatibility",
        "201",
        reference("Artifact"),
    );
    upload["parameters"] = json!([
        parameter(
            "X-Zeesm-Artifact-Kind",
            "header",
            true,
            json!({"enum":["ota","profile","backup_import"]})
        ),
        parameter(
            "X-Zeesm-Artifact-Length",
            "header",
            true,
            json!({"type":"integer","minimum":1,"maximum":134217728})
        ),
        parameter(
            "X-Zeesm-Artifact-Sha256",
            "header",
            true,
            json!({"type":"string","pattern":"^[0-9a-f]{64}$"})
        ),
        parameter(
            "X-Zeesm-Artifact-For",
            "header",
            false,
            json!({"type":"string","minLength":1,"maxLength":256})
        )
    ]);
    upload["requestBody"] = json!({"required":true,"content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}});
    upload["description"] = json!(
        "Requires the kind's management scope. OTA images are at most 32 MiB, profile catalogs 64 MiB and backup imports 128 MiB. Exact declared length and SHA-256 are mandatory; Content-Length must agree if provided. No Content-Encoding. Ten-second input-stall timeout and 300-second transfer deadline. Successful uploads expire after 24 hours from creation; upload does not activate content. An administrator can stage the artifact for an enrolled MCP subject that holds the kind's scope by naming it in X-Zeesm-Artifact-For; the subject then owns it."
    );
    paths["/api/v1/artifacts"] = json!({"post":upload});
    paths["/api/v1/artifacts/{id}"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":{
        "summary":"Download an owned or administrator-visible artifact with current read and kind-specific management permission",
        "description":"Backup imports cannot be downloaded as exports. Expired records return 410 until cleanup, then 404. Midstream revocation, integrity failure, resource exhaustion or deadline aborts the response. The final chunk is withheld until the digest matches. A digest is not a signature.",
        "responses":{"200":{"description":"Bounded binary stream","headers":{"X-Zeesm-Artifact-Sha256":{"schema":{"type":"string","pattern":"^[0-9a-f]{64}$"}}},"content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}},"default":response("Structured API error before streaming begins",reference("Error"))}}});
}
