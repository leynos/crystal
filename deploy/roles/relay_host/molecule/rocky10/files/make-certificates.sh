#!/usr/bin/env bash
# Creates an authority with three client certificates, and a second authority
# with one, in the directory named by the first argument.
set -euo pipefail

rm -rf -- "$1"
mkdir -p -- "$1"
cd -- "$1"
umask 077

key=(-newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes)

authority() {
  openssl req -x509 "${key[@]}" -days 2 -subj "/CN=$1" \
    -addext keyUsage=critical,keyCertSign,cRLSign -keyout "$1.key" -out "$1.pem"
}

client() {
  openssl req -new "${key[@]}" -subj "/CN=$1" -keyout "$1.key" -out "$1.csr"
  openssl x509 -req -in "$1.csr" -CA "$2.pem" -CAkey "$2.key" -CAcreateserial \
    -days 2 -out "$1.pem" \
    -extfile <(printf 'extendedKeyUsage=clientAuth\nauthorityKeyIdentifier=keyid\n')
}

authority ca
authority other-ca
client current ca
client next ca
client unlisted ca
client foreign other-ca
tar -cf clients.tar current.* next.* unlisted.* foreign.*
