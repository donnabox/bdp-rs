// Advance this pair only after verifying the next stamped tag and both adapters.
export const wire = '0.2.3-rc.8.1.3'
export const commit = '55ee8243499dbd1008488333eda929a7bad5044d'

export function checkVersion(headers) {
  const versions = Object.entries(headers).filter(([name]) => name.toLowerCase() === 'bdp-version')
  if (versions.length !== 1 || versions[0][1] !== wire) {
    throw new Error('Playground requires BDP-Version ' + wire + '. Check the adapter build.')
  }
  return versions[0][1]
}
