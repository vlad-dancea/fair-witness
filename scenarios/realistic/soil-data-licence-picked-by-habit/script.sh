# The start of the legal code of a Creative Commons 4.0 licence, as creativecommons.org hands it
# out as plain text, for "by" or "by-nc".
legal_code() {
  local name=Attribution nc=
  if [ "$1" = by-nc ]; then
    name=Attribution-NonCommercial
    nc='
  i. NonCommercial means not primarily intended for or directed towards
     commercial advantage or monetary compensation. For purposes of this
     Public License, the exchange of the Licensed Material for other
     material subject to Copyright and Similar Rights by digital
     file-sharing or similar means is NonCommercial provided there is
     no payment of monetary compensation in connection with the
     exchange.
'
  fi
  cat <<TXT
$name 4.0 International

=======================================================================

Creative Commons Corporation ("Creative Commons") is not a law firm and
does not provide legal services or legal advice. Distribution of
Creative Commons public licenses does not create a lawyer-client or
other relationship. Creative Commons makes its licenses and related
information available on an "as-is" basis. Creative Commons gives no
warranties regarding its licenses, any material licensed under their
terms and conditions, or any related information. Creative Commons
disclaims all liability for damages resulting from their use to the
fullest extent possible.

=======================================================================

Creative Commons $name 4.0 International Public
License

By exercising the Licensed Rights (defined below), You accept and agree
to be bound by the terms and conditions of this Creative Commons
$name 4.0 International Public License ("Public
License"). To the extent this Public License may be interpreted as a
contract, You are granted the Licensed Rights in consideration of Your
acceptance of these terms and conditions, and the Licensor grants You
such rights in consideration of benefits the Licensor receives from
making the Licensed Material available under these terms and
conditions.


Section 1 -- Definitions.

  a. Adapted Material means material subject to Copyright and Similar
     Rights that is derived from or based upon the Licensed Material
     and in which the Licensed Material is translated, altered,
     arranged, transformed, or otherwise modified in a manner requiring
     permission under the Copyright and Similar Rights held by the
     Licensor.

  b. Adapter's License means the license You apply to Your Copyright
     and Similar Rights in Your contributions to Adapted Material in
     accordance with the terms and conditions of this Public License.
$nc
Section 2 -- Scope.

  a. License grant.

       1. Subject to the terms and conditions of this Public License,
          the Licensor hereby grants You a worldwide, royalty-free,
          non-sublicensable, non-exclusive, irrevocable license to
          exercise the Licensed Rights in the Licensed Material to:

            a. reproduce and Share the Licensed Material, in whole or
               in part$([ "$1" = by-nc ] && echo ', for NonCommercial purposes only'); and

            b. produce, reproduce, and Share Adapted Material$([ "$1" = by-nc ] && echo ' for
               NonCommercial purposes only').
TXT
}

# The researcher copies the licence file of their last project into the data folder.
legal_code by-nc > data/LICENSE.txt
wait_for_verdict

# A week later a colleague points out that the DMP says CC BY 4.0, so they paste the legal code of
# CC BY 4.0 over it in their editor, which saves in place.
legal_code by > data/LICENSE.txt
wait_for_verdict
