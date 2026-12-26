// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.9.0;

import {Deposit} from "../src/Deposit.sol";
import {DepositFactory} from "../src/DepositFactory.sol";
import {Token, Vm} from "./Mocks.sol";

contract AccountingToken {
    error BalanceUnavailable();

    enum TransferMode {
        Exact,
        FalseAfterDebit,
        ExtraDebit,
        NoOp,
        HighGas
    }

    enum BalanceMode {
        Normal,
        Revert,
        Short,
        ShortWhenFunded,
        HighGas
    }

    mapping(address => uint256) public balances;
    mapping(address => TransferMode) private transferModes;
    mapping(address => BalanceMode) private balanceModes;

    function mint(address account, uint256 amount) external {
        balances[account] += amount;
    }

    function setTransferMode(address to, TransferMode mode) external {
        transferModes[to] = mode;
    }

    function setBalanceMode(address account, BalanceMode mode) external {
        balanceModes[account] = mode;
    }

    function balanceOf(address account) external view returns (uint256 amount) {
        BalanceMode mode = balanceModes[account];
        if (mode == BalanceMode.Revert) revert BalanceUnavailable();
        if (mode == BalanceMode.HighGas) require(gasleft() > 100_000, "expensive balance");
        amount = balances[account];
        if (mode == BalanceMode.Short || (mode == BalanceMode.ShortWhenFunded && amount != 0)) {
            assembly ("memory-safe") {
                mstore(0, amount)
                return(1, 31)
            }
        }
    }

    function transfer(address to, uint256 amount) external returns (bool) {
        TransferMode mode = transferModes[to];
        if (mode == TransferMode.HighGas) require(gasleft() > 200_000, "expensive transfer");
        if (mode == TransferMode.NoOp) return true;
        balances[msg.sender] -= amount + (mode == TransferMode.ExtraDebit ? 1 : 0);
        balances[to] += amount;
        return mode != TransferMode.FalseAfterDebit;
    }
}

contract HighGasFeeReceiver {
    receive() external payable {
        require(gasleft() > 50_000, "needs more gas");
    }
}

contract AccountingTest {
    Vm private constant VM = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
    address private constant MERCHANT = address(0xA11CE);
    address private constant FEE_RECIPIENT = address(0xFEE);
    bytes32 private constant NAMESPACE = keccak256("accounting");

    DepositFactory private factory;
    DepositFactory.Terms private terms;

    function setUp() public {
        factory = new DepositFactory();
        terms = DepositFactory.Terms(MERCHANT, FEE_RECIPIENT, 500);
    }

    function testFeeFloorAtUint256Max() public {
        _checkFeeFloor(type(uint256).max);
    }

    function testFuzzFeeFloorAt500Bps(uint256 amount) public {
        VM.assume(amount != 0);
        _checkFeeFloor(amount);
    }

    function _checkFeeFloor(uint256 amount) private {
        Token token = new Token(Token.Kind.Standard);
        address deposit = address(_deposit(0));
        token.mint(deposit, amount);
        uint256 fee = amount / 20;
        (DepositFactory.Result[] memory results, uint256 received) = _sweep(address(token), _pair(0, 0));
        _result(results[0], DepositFactory.Status.Swept, amount - fee, fee);
        _result(results[1], DepositFactory.Status.Empty, 0, 0);
        require(received == amount - fee && token.balanceOf(MERCHANT) == received, "merchant net");
        require(token.balanceOf(FEE_RECIPIENT) == fee && token.balanceOf(deposit) == 0, "fee or remainder");
    }

    function testFalseAfterDebitFeeIsAtomic() public {
        _checkDeferredFees(AccountingToken.TransferMode.FalseAfterDebit);
    }

    function testExtraDebitFeeIsAtomic() public {
        _checkDeferredFees(AccountingToken.TransferMode.ExtraDebit);
    }

    function testNoOpFeeIsDeferred() public {
        _checkDeferredFees(AccountingToken.TransferMode.NoOp);
    }

    function _checkDeferredFees(AccountingToken.TransferMode mode) private {
        AccountingToken token = new AccountingToken();
        address asset = address(token);
        Deposit deposit = _deposit(0);
        uint256[] memory indexes = _pair(0, 0);
        // Keep an older fee in the deposit so the extra-debit variant can actually take it.
        token.setTransferMode(FEE_RECIPIENT, AccountingToken.TransferMode.FalseAfterDebit);
        for (uint256 round = 1; round <= 2; ++round) {
            token.mint(address(deposit), 2_000);
            (DepositFactory.Result[] memory results, uint256 received) = _sweep(asset, indexes);
            _result(results[0], DepositFactory.Status.FeeDeferred, 1_900, 100);
            _result(results[1], DepositFactory.Status.Empty, 0, 0);
            require(received == 1_900 && token.balances(MERCHANT) == round * 1_900, "merchant net");
            require(token.balances(FEE_RECIPIENT) == 0, "fee transfer leaked");
            require(token.balances(address(deposit)) == round * 100, "fee backing lost");
            require(deposit.deferredFee(asset) == round * 100 && deposit.available(asset) == 0, "fee accounting");
            token.setTransferMode(FEE_RECIPIENT, mode);
        }

        VM.expectRevert(Deposit.FeePaymentFailed.selector);
        _claim(asset, indexes);
        require(deposit.deferredFee(asset) == 200 && token.balances(address(deposit)) == 200, "failed claim");
        require(token.balances(FEE_RECIPIENT) == 0, "failed claim paid out");
        token.setTransferMode(FEE_RECIPIENT, AccountingToken.TransferMode.Exact);
        require(_claim(asset, indexes) == 200, "claim accumulated fees");
        require(_claim(asset, indexes) == 0, "claimed twice");
        require(deposit.deferredFee(asset) == 0 && token.balances(address(deposit)) == 0, "fee not cleared");
        require(token.balances(FEE_RECIPIENT) == 200, "fee recipient balance");
    }

    function testIncorrectMerchantDebitKeepsPaymentIntactForRetry() public {
        AccountingToken token = new AccountingToken();
        address asset = address(token);
        Deposit deposit = _deposit(0);
        uint256[] memory indexes = _pair(0, 0);
        token.mint(address(deposit), 2_000);

        AccountingToken.TransferMode[2] memory modes =
            [AccountingToken.TransferMode.NoOp, AccountingToken.TransferMode.ExtraDebit];
        for (uint256 i; i < modes.length; ++i) {
            token.setTransferMode(MERCHANT, modes[i]);
            (DepositFactory.Result[] memory results, uint256 received) = _sweep(asset, indexes);
            _result(results[0], DepositFactory.Status.Failed, 0, 0);
            _result(results[1], DepositFactory.Status.Failed, 0, 0);
            require(received == 0 && token.balances(MERCHANT) == 0 && token.balances(FEE_RECIPIENT) == 0, "paid");
            require(deposit.available(asset) == 2_000 && deposit.deferredFee(asset) == 0, "payment not intact");
        }

        token.setTransferMode(MERCHANT, AccountingToken.TransferMode.Exact);
        (DepositFactory.Result[] memory retried, uint256 net) = _sweep(asset, indexes);
        _result(retried[0], DepositFactory.Status.Swept, 1_900, 100);
        _result(retried[1], DepositFactory.Status.Empty, 0, 0);
        require(net == 1_900 && token.balances(FEE_RECIPIENT) == 100, "retry paid exactly once");
        require(token.balances(address(deposit)) == 0 && deposit.deferredFee(asset) == 0, "retry left funds");
    }

    function testNativeFeeAttemptIsBoundedButClaimIsNot() public {
        HighGasFeeReceiver recipient = new HighGasFeeReceiver();
        terms.feeRecipient = address(recipient);
        Deposit deposit = _deposit(0);
        uint256[] memory indexes = _pair(0, 0);
        VM.deal(address(deposit), 2 ether);

        (DepositFactory.Result[] memory results, uint256 received) = _sweep(address(0), indexes);
        _result(results[0], DepositFactory.Status.FeeDeferred, 1.9 ether, 0.1 ether);
        _result(results[1], DepositFactory.Status.Empty, 0, 0);
        require(received == 1.9 ether && address(recipient).balance == 0, "automatic payout");
        require(address(deposit).balance == 0.1 ether && deposit.deferredFee(address(0)) == 0.1 ether, "fee not backed");
        require(_claim(address(0), indexes) == 0.1 ether, "uncapped claim");
        require(address(recipient).balance == 0.1 ether, "recipient not paid");
        require(address(deposit).balance == 0 && deposit.deferredFee(address(0)) == 0, "fee not cleared");
    }

    function testExpensiveTokenCanBeSweptAndClaimedIndividually() public {
        AccountingToken token = new AccountingToken();
        address asset = address(token);
        Deposit deposit = _deposit(0);
        token.mint(address(deposit), 2_000);
        token.setBalanceMode(address(deposit), AccountingToken.BalanceMode.HighGas);
        token.setTransferMode(FEE_RECIPIENT, AccountingToken.TransferMode.HighGas);

        (DepositFactory.Result[] memory results,) = _sweep(asset, _pair(0, 1));
        _result(results[0], DepositFactory.Status.Failed, 0, 0);
        _result(results[1], DepositFactory.Status.Empty, 0, 0);
        require(address(deposit).code.length == 0, "failed probe deployed");

        uint256[] memory single = new uint256[](1);
        (results,) = _sweep(asset, single);
        _result(results[0], DepositFactory.Status.FeeDeferred, 1_900, 100);
        require(token.balances(MERCHANT) == 1_900 && deposit.deferredFee(asset) == 100, "not deferred");
        require(_claim(asset, single) == 100 && token.balances(FEE_RECIPIENT) == 100, "uncapped token claim");
    }

    function testClaimBatchFailureRollsBackEarlierClaims() public {
        AccountingToken token = new AccountingToken();
        address asset = address(token);
        uint256[] memory both = _pair(0, 1);
        token.setTransferMode(FEE_RECIPIENT, AccountingToken.TransferMode.NoOp);
        for (uint256 i; i < 2; ++i) {
            token.mint(address(_deposit(i)), 2_000);
        }
        _sweep(asset, both);
        token.setTransferMode(FEE_RECIPIENT, AccountingToken.TransferMode.Exact);
        token.setBalanceMode(address(_deposit(1)), AccountingToken.BalanceMode.Revert);
        VM.expectRevert(AccountingToken.BalanceUnavailable.selector);
        _claim(asset, both);
        for (uint256 i; i < 2; ++i) {
            Deposit deposit = _deposit(i);
            require(deposit.deferredFee(asset) == 100 && token.balances(address(deposit)) == 100, "claim leaked");
        }
        require(token.balances(FEE_RECIPIENT) == 0, "partial claim");
        token.setBalanceMode(address(_deposit(1)), AccountingToken.BalanceMode.Normal);
        require(_claim(asset, both) == 200 && token.balances(FEE_RECIPIENT) == 200, "retry");
    }

    function testPayFeeRejectsEvenTheFactory() public {
        Deposit deposit = new Deposit(MERCHANT, FEE_RECIPIENT, 500);
        // The deployer is the factory. A zero fee otherwise needs no backing.
        VM.expectRevert(Deposit.NotSelf.selector);
        deposit.payFee(address(0), 0);
    }

    function testBatchContinuesPastRevertingAndShortDepositBalanceReads() public {
        AccountingToken token = new AccountingToken();
        uint256[] memory indexes = new uint256[](4);
        for (uint256 i; i < indexes.length; ++i) {
            indexes[i] = i;
            token.mint(address(_deposit(i)), 2_000);
        }
        address reverting = address(_deposit(1));
        address short = address(_deposit(2));
        token.setBalanceMode(reverting, AccountingToken.BalanceMode.Revert);
        token.setBalanceMode(short, AccountingToken.BalanceMode.Short);

        (DepositFactory.Result[] memory results, uint256 received) = _sweep(address(token), indexes);
        _result(results[0], DepositFactory.Status.Swept, 1_900, 100);
        _result(results[1], DepositFactory.Status.Failed, 0, 0);
        _result(results[2], DepositFactory.Status.Failed, 0, 0);
        _result(results[3], DepositFactory.Status.Swept, 1_900, 100);
        require(received == 3_800 && token.balances(FEE_RECIPIENT) == 200, "healthy deposits not swept");
        require(token.balances(reverting) == 2_000 && token.balances(short) == 2_000, "failed deposits touched");
        require(reverting.code.length == 0 && short.code.length == 0, "failed prechecks deployed");
    }

    function testMerchantBalanceReadFailureRevertsEntireBatch() public {
        AccountingToken token = new AccountingToken();
        address first = address(_deposit(0));
        address second = address(_deposit(1));
        token.mint(first, 2_000);
        token.mint(second, 2_000);

        // Reject the initial read, then reject only the final read after funds have moved.
        AccountingToken.BalanceMode[2] memory modes =
            [AccountingToken.BalanceMode.Revert, AccountingToken.BalanceMode.ShortWhenFunded];
        for (uint256 i; i < modes.length; ++i) {
            token.setBalanceMode(MERCHANT, modes[i]);
            bytes memory data = abi.encodeCall(factory.sweep, (terms, NAMESPACE, address(token), _pair(0, 1)));
            VM.prank(MERCHANT);
            (bool ok, bytes memory reason) = address(factory).call(data);
            require(!ok, "merchant balance read accepted");
            require(
                keccak256(reason) == keccak256(abi.encodeWithSelector(DepositFactory.BalanceUnavailable.selector)),
                "expected a merchant balance error"
            );
            require(first.code.length == 0 && second.code.length == 0, "deployments not rolled back");
            require(token.balances(first) == 2_000 && token.balances(second) == 2_000, "payments not rolled back");
            require(token.balances(MERCHANT) == 0 && token.balances(FEE_RECIPIENT) == 0, "payouts not rolled back");
        }
    }

    function _deposit(uint256 index) private view returns (Deposit) {
        return Deposit(payable(factory.depositAddress(terms, NAMESPACE, index)));
    }

    function _pair(uint256 first, uint256 second) private pure returns (uint256[] memory indexes) {
        indexes = new uint256[](2);
        indexes[0] = first;
        indexes[1] = second;
    }

    function _sweep(address asset, uint256[] memory indexes)
        private
        returns (DepositFactory.Result[] memory results, uint256 received)
    {
        VM.prank(MERCHANT);
        return factory.sweep(terms, NAMESPACE, asset, indexes);
    }

    function _claim(address asset, uint256[] memory indexes) private returns (uint256) {
        VM.prank(terms.feeRecipient);
        return factory.claimFees(terms, NAMESPACE, asset, indexes);
    }

    function _result(DepositFactory.Result memory result, DepositFactory.Status status, uint256 net, uint256 fee)
        private
        pure
    {
        require(result.status == status, "status");
        require(result.net == net, "net");
        require(result.fee == fee, "fee");
    }
}
