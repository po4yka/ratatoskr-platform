//! The `OpenAPI` description of the routes in `library_organize`.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

const fn id(name: &'static str, description: &'static str) -> Parameter {
    Parameter {
        name,
        location: In::Path,
        required: true,
        format: Some("uuid"),
        description,
    }
}

const TAG_ID: Parameter = id("tag_id", "The identity of a tag of the caller.");
const COLLECTION_ID: Parameter = id(
    "collection_id",
    "The identity of a collection of the caller.",
);
const ANALYSIS_ID: Parameter = id("analysis_id", "The `analysis_id` of a library item.");
const LIMIT: Parameter = Parameter {
    name: "limit",
    location: In::Query,
    required: false,
    format: Some("uint32"),
    description: "Page size from 1 through 100; defaults to 25.",
};
const OFFSET: Parameter = Parameter {
    name: "offset",
    location: In::Query,
    required: false,
    format: Some("uint64"),
    description: "Non-negative zero-based page offset; defaults to 0.",
};

/// `GET /v1/library/tags`.
pub(crate) const LIST_TAGS_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/library/tags",
    operation_id: "listLibraryTags",
    summary: "List the tags",
    description: "Returns a bounded page of the caller's tags, by name.",
    tag: "library",
    security: Security::Session,
    parameters: &[LIMIT, OFFSET],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "A bounded page of tags.",
            payload: Some(Payload::Json("LibraryTagPage")),
        },
        ResponseDoc {
            status: 400,
            description: "The page bounds are not valid, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `POST /v1/library/tags`.
pub(crate) const CREATE_TAG_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/library/tags",
    operation_id: "createLibraryTag",
    summary: "Create a tag",
    description: "Creates a tag. A name is unique for the caller, so a repeated request creates no second tag and gets the conflict.",
    tag: "library",
    security: Security::Session,
    parameters: &[],
    request: Some(Payload::Json("LibraryName")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The new tag.",
            payload: Some(Payload::Json("LibraryTag")),
        },
        ResponseDoc {
            status: 400,
            description: "The name is empty, has U+0000 or more than 128 characters, or a member is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "`platform.library.name_taken`: another tag of the caller has this name, without regard to case.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `PATCH /v1/library/tags/{tag_id}`.
pub(crate) const RENAME_TAG_DOC: RouteDoc = RouteDoc {
    method: Method::Patch,
    path: "/v1/library/tags/{tag_id}",
    operation_id: "renameLibraryTag",
    summary: "Rename a tag",
    description: "Renames a tag and never merges two tags. A tag can change the case of its own name.",
    tag: "library",
    security: Security::Session,
    parameters: &[TAG_ID],
    request: Some(Payload::Json("LibraryName")),
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The tag has the name.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "The identifier is not a UUID, or the name is not valid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The tag is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "`platform.library.name_taken`: another tag of the caller has this name, without regard to case.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `DELETE /v1/library/tags/{tag_id}`.
pub(crate) const DELETE_TAG_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/library/tags/{tag_id}",
    operation_id: "deleteLibraryTag",
    summary: "Delete a tag",
    description: "Removes the tag from every analysis and deletes it. It deletes no analysis.",
    tag: "library",
    security: Security::Session,
    parameters: &[TAG_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The tag is deleted.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "An identifier is not a UUID.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The tag is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `PUT /v1/library/items/{analysis_id}/tags/{tag_id}`.
pub(crate) const TAG_ITEM_DOC: RouteDoc = RouteDoc {
    method: Method::Put,
    path: "/v1/library/items/{analysis_id}/tags/{tag_id}",
    operation_id: "tagLibraryItem",
    summary: "Tag one analysis",
    description: "Gives the analysis the tag. Repeating the request changes nothing.",
    tag: "library",
    security: Security::Session,
    parameters: &[ANALYSIS_ID, TAG_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The analysis has the tag.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "An identifier is not a UUID.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The analysis or the tag is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "`platform.library.tag_limit_reached`: the analysis has 100 tags already.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `DELETE /v1/library/items/{analysis_id}/tags/{tag_id}`.
pub(crate) const UNTAG_ITEM_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/library/items/{analysis_id}/tags/{tag_id}",
    operation_id: "untagLibraryItem",
    summary: "Remove a tag from one analysis",
    description: "Takes the tag from the analysis. The tag itself stays.",
    tag: "library",
    security: Security::Session,
    parameters: &[ANALYSIS_ID, TAG_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The analysis no longer has the tag.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "An identifier is not a UUID.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The analysis does not have the tag, or one of them is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `GET /v1/library/collections`.
pub(crate) const LIST_COLLECTIONS_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/library/collections",
    operation_id: "listLibraryCollections",
    summary: "List the collections",
    description: "Returns a bounded page of the caller's collections, the last changed first.",
    tag: "library",
    security: Security::Session,
    parameters: &[LIMIT, OFFSET],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "A bounded page of collections.",
            payload: Some(Payload::Json("LibraryCollectionPage")),
        },
        ResponseDoc {
            status: 400,
            description: "The page bounds are not valid, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `POST /v1/library/collections`.
pub(crate) const CREATE_COLLECTION_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/library/collections",
    operation_id: "createLibraryCollection",
    summary: "Create a collection",
    description: "Creates an empty collection. A name is unique for the caller, so a repeated request creates no second collection and gets the conflict.",
    tag: "library",
    security: Security::Session,
    parameters: &[],
    request: Some(Payload::Json("LibraryName")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The new collection.",
            payload: Some(Payload::Json("LibraryCollection")),
        },
        ResponseDoc {
            status: 400,
            description: "The name is empty, has U+0000 or more than 256 characters, or a member is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "`platform.library.name_taken`: another collection of the caller has this name, without regard to case.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `GET /v1/library/collections/{collection_id}`.
pub(crate) const READ_COLLECTION_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/library/collections/{collection_id}",
    operation_id: "readLibraryCollection",
    summary: "List the items of a collection",
    description: "Returns the name of the collection, the number of all its items and a bounded page of them, by position. An item with a null `analysis_id` names a source without an analysis.",
    tag: "library",
    security: Security::Session,
    parameters: &[COLLECTION_ID, LIMIT, OFFSET],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "A bounded page of items.",
            payload: Some(Payload::Json("LibraryCollectionItemPage")),
        },
        ResponseDoc {
            status: 400,
            description: "The identifier is not a UUID, the page bounds are not valid, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The collection is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `PATCH /v1/library/collections/{collection_id}`.
pub(crate) const RENAME_COLLECTION_DOC: RouteDoc = RouteDoc {
    method: Method::Patch,
    path: "/v1/library/collections/{collection_id}",
    operation_id: "renameLibraryCollection",
    summary: "Rename a collection",
    description: "Renames a collection and never merges two collections. A collection can change the case of its own name.",
    tag: "library",
    security: Security::Session,
    parameters: &[COLLECTION_ID],
    request: Some(Payload::Json("LibraryName")),
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The collection has the name.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "The identifier is not a UUID, or the name is not valid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The collection is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "`platform.library.name_taken`: another collection of the caller has this name, without regard to case.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `DELETE /v1/library/collections/{collection_id}`.
pub(crate) const DELETE_COLLECTION_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/library/collections/{collection_id}",
    operation_id: "deleteLibraryCollection",
    summary: "Delete a collection",
    description: "Deletes the collection with its list of items. It deletes no analysis.",
    tag: "library",
    security: Security::Session,
    parameters: &[COLLECTION_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The collection is deleted.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "An identifier is not a UUID.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The collection is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `PUT /v1/library/collections/{collection_id}/items/{analysis_id}`.
pub(crate) const PLACE_COLLECTION_ITEM_DOC: RouteDoc = RouteDoc {
    method: Method::Put,
    path: "/v1/library/collections/{collection_id}/items/{analysis_id}",
    operation_id: "placeLibraryCollectionItem",
    summary: "Add an analysis to a collection, or move it",
    description: "Puts the analysis at `position`; the other items keep their order. Without `position`, a new item goes to the end and an item that is in the collection stays. Repeating the request changes nothing.",
    tag: "library",
    security: Security::Session,
    parameters: &[COLLECTION_ID, ANALYSIS_ID],
    request: Some(Payload::Json("PlaceCollectionItem")),
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The analysis is in the collection.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "An identifier is not a UUID, the body is not valid, or the position is after the end of the collection.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The collection or the analysis is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `DELETE /v1/library/collections/{collection_id}/items/{analysis_id}`.
pub(crate) const REMOVE_COLLECTION_ITEM_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/library/collections/{collection_id}/items/{analysis_id}",
    operation_id: "removeLibraryCollectionItem",
    summary: "Remove an analysis from a collection",
    description: "Takes the analysis from the collection and closes its gap. The analysis itself stays.",
    tag: "library",
    security: Security::Session,
    parameters: &[COLLECTION_ID, ANALYSIS_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The analysis is no longer in the collection.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "An identifier is not a UUID.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The item is not in the collection, or the collection is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};
