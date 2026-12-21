const form = document.getElementById('passkey')
form.onsubmit = async event => {
  event.preventDefault()
  const button = form.querySelector('button')
  button.disabled = true
  const encode = buffer => btoa(String.fromCharCode(...new Uint8Array(buffer)))
    .replaceAll('+', '-').replaceAll('/', '_').replaceAll('=', '')
  try {
    const publicKey = JSON.parse(form.dataset.options)
    publicKey.challenge = Uint8Array.from(atob(publicKey.challenge.replaceAll('-', '+').replaceAll('_', '/')), c => c.charCodeAt(0))
    const {type, id, rawId, response} = await navigator.credentials.get({publicKey})
    form.elements.credential.value = JSON.stringify({
      type, id, rawId: encode(rawId),
      response: {
        clientDataJSON: encode(response.clientDataJSON),
        authenticatorData: encode(response.authenticatorData),
        signature: encode(response.signature),
        userHandle: encode(response.userHandle),
      }
    })
    form.submit()
  } catch {
    form.querySelector('[role=status]').textContent = 'Could not verify your passkey. Try again.'
    button.disabled = false
  }
}
