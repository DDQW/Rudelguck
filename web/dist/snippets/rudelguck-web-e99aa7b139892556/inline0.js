
function b64urlToBuffer(value) {
    const padded = value + "=".repeat((4 - (value.length % 4)) % 4);
    const binary = atob(padded.replace(/-/g, "+").replace(/_/g, "/"));
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
    return bytes.buffer;
}

function bufferToB64url(buffer) {
    const bytes = new Uint8Array(buffer);
    let binary = "";
    for (const byte of bytes) binary += String.fromCharCode(byte);
    return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function prepareCreation(publicKey) {
    const prepared = { ...publicKey };
    prepared.challenge = b64urlToBuffer(publicKey.challenge);
    prepared.user = { ...publicKey.user, id: b64urlToBuffer(publicKey.user.id) };
    if (publicKey.excludeCredentials) {
        prepared.excludeCredentials = publicKey.excludeCredentials.map((entry) => ({
            ...entry,
            id: b64urlToBuffer(entry.id),
        }));
    }
    return prepared;
}

function prepareRequest(publicKey) {
    const prepared = { ...publicKey };
    prepared.challenge = b64urlToBuffer(publicKey.challenge);
    if (publicKey.allowCredentials) {
        prepared.allowCredentials = publicKey.allowCredentials.map((entry) => ({
            ...entry,
            id: b64urlToBuffer(entry.id),
        }));
    }
    return prepared;
}

function serializeAttestation(credential) {
    const response = credential.response;
    return {
        id: credential.id,
        rawId: bufferToB64url(credential.rawId),
        type: credential.type,
        response: {
            attestationObject: bufferToB64url(response.attestationObject),
            clientDataJSON: bufferToB64url(response.clientDataJSON),
            transports: response.getTransports ? response.getTransports() : undefined,
        },
        clientExtensionResults: credential.getClientExtensionResults ? credential.getClientExtensionResults() : {},
    };
}

function serializeAssertion(credential) {
    const response = credential.response;
    return {
        id: credential.id,
        rawId: bufferToB64url(credential.rawId),
        type: credential.type,
        response: {
            authenticatorData: bufferToB64url(response.authenticatorData),
            clientDataJSON: bufferToB64url(response.clientDataJSON),
            signature: bufferToB64url(response.signature),
            userHandle: response.userHandle ? bufferToB64url(response.userHandle) : null,
        },
        clientExtensionResults: credential.getClientExtensionResults ? credential.getClientExtensionResults() : {},
    };
}

export function passkey_supported() {
    return typeof PublicKeyCredential !== "undefined" && !!navigator.credentials;
}

export async function passkey_create(optionsJson) {
    try {
        const options = JSON.parse(optionsJson);
        const credential = await navigator.credentials.create({
            publicKey: prepareCreation(options.publicKey),
        });
        if (!credential) throw new Error("No passkey was created.");
        return JSON.stringify({ ok: true, credential: serializeAttestation(credential) });
    } catch (error) {
        return JSON.stringify({ ok: false, error: error && error.message ? error.message : String(error) });
    }
}

export async function passkey_get(optionsJson) {
    try {
        const options = JSON.parse(optionsJson);
        const credential = await navigator.credentials.get({
            publicKey: prepareRequest(options.publicKey),
        });
        if (!credential) throw new Error("No passkey was returned.");
        return JSON.stringify({ ok: true, credential: serializeAssertion(credential) });
    } catch (error) {
        return JSON.stringify({ ok: false, error: error && error.message ? error.message : String(error) });
    }
}
